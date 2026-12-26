package com.phoneconnect.network

import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import com.phoneconnect.data.FileTransferUiState
import com.phoneconnect.data.TlsIdentity
import com.phoneconnect.proto.v1.DataStreamHeader
import com.phoneconnect.proto.v1.FileComplete
import com.phoneconnect.proto.v1.FileEntry
import com.phoneconnect.proto.v1.FileOffer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.InetSocketAddress
import java.security.MessageDigest
import java.util.UUID
import javax.net.ssl.SSLSocket

class FileTransferClient(
    private val context: Context,
    private val control: ControlClientManager,
    private val scope: CoroutineScope,
) {
    private val _state = MutableStateFlow(FileTransferUiState())
    val state: StateFlow<FileTransferUiState> = _state.asStateFlow()

    private var transferJob: Job? = null

    private data class LocalFileItem(
        val fileId: String,
        val uri: Uri,
        val relativePath: String,
        val sizeBytes: Long,
        val sha256: String,
    )

    fun sendUris(uris: List<Uri>) {
        if (uris.isEmpty()) return
        val pc = control.connectionState.value.activePc ?: return

        transferJob?.cancel()
        transferJob = scope.launch(Dispatchers.IO) {
            val transferId = UUID.randomUUID().toString()
            try {
                _state.value = FileTransferUiState(
                    activeTransferId = transferId,
                    inProgress = true,
                    statusText = "Đang chuẩn bị và tính SHA-256…",
                )

                val items = uris.mapIndexedNotNull { idx, uri ->
                    buildLocalFileItem("f-$idx", uri, resolveDisplayName(uri))
                }
                executeTransfer(transferId, pc.host, pc.certFingerprintSha256, items)
            } catch (e: Throwable) {
                _state.value = _state.value.copy(
                    inProgress = false,
                    statusText = "Lỗi truyền tệp: ${e.message}",
                )
            }
        }
    }

    fun sendFolderTree(treeUri: Uri) {
        val pc = control.connectionState.value.activePc ?: return
        transferJob?.cancel()
        transferJob = scope.launch(Dispatchers.IO) {
            val transferId = UUID.randomUUID().toString()
            try {
                _state.value = FileTransferUiState(
                    activeTransferId = transferId,
                    inProgress = true,
                    statusText = "Đang quét thư mục và tính SHA-256…",
                )

                val rootDocId = DocumentsContract.getTreeDocumentId(treeUri)
                val items = mutableListOf<LocalFileItem>()
                collectTreeFiles(treeUri, rootDocId, "", items)
                executeTransfer(transferId, pc.host, pc.certFingerprintSha256, items)
            } catch (e: Throwable) {
                _state.value = _state.value.copy(
                    inProgress = false,
                    statusText = "Lỗi truyền thư mục: ${e.message}",
                )
            }
        }
    }

    fun cancelActive() {
        val id = _state.value.activeTransferId
        transferJob?.cancel()
        transferJob = null
        if (id != null) {
            control.sendFileCancel(id)
        }
        _state.value = FileTransferUiState(
            inProgress = false,
            statusText = "Đã hủy truyền tệp",
        )
    }

    private suspend fun executeTransfer(
        transferId: String,
        host: String,
        serverFp: String,
        items: List<LocalFileItem>,
    ) {
        if (items.isEmpty()) {
            _state.value = FileTransferUiState(statusText = "Không tìm thấy tệp nào để gửi")
            return
        }

        val totalBytes = items.sumOf { it.sizeBytes }
        val offer = FileOffer.newBuilder()
            .setTransferId(transferId)
            .setTotalBytes(totalBytes)
            .addAllFiles(
                items.map { item ->
                    FileEntry.newBuilder()
                        .setFileId(item.fileId)
                        .setRelativePath(item.relativePath)
                        .setSizeBytes(item.sizeBytes)
                        .setSha256(item.sha256)
                        .build()
                }
            )
            .build()

        val ack = control.sendFileOfferAndAwaitAck(offer)
        if (!ack.accepted) {
            _state.value = FileTransferUiState(
                inProgress = false,
                statusText = "Desktop từ chối: ${ack.rejectReason}",
            )
            return
        }

        val resumeMap = ack.resumeInfoList.associateBy { it.fileId }
        val dataPort = ack.dataPort.takeIf { it > 0 } ?: 45680
        var totalSent = 0L

        items.forEachIndexed { idx, item ->
            val info = resumeMap[item.fileId]
            if (info?.alreadyCompleted == true) {
                totalSent += item.sizeBytes
                return@forEachIndexed
            }

            val offset = info?.resumeOffset ?: 0L
            val length = (item.sizeBytes - offset).coerceAtLeast(0L)
            totalSent += offset

            _state.value = FileTransferUiState(
                activeTransferId = transferId,
                currentFileName = item.relativePath,
                completedFiles = idx,
                totalFiles = items.size,
                bytesSent = totalSent,
                totalBytes = totalBytes,
                inProgress = true,
                statusText = "Đang gửi ${item.relativePath}…",
            )

            val sslCtx = TlsIdentity.buildClientSslContext(serverFp)
            val sock = (sslCtx.socketFactory.createSocket() as SSLSocket).apply {
                enabledProtocols = arrayOf("TLSv1.3")
                connect(InetSocketAddress(host, dataPort), 10_000)
                startHandshake()
            }

            sock.use { s ->
                val out = DataOutputStream(s.outputStream)
                val input = DataInputStream(s.inputStream)

                val header = DataStreamHeader.newBuilder()
                    .setTransferId(transferId)
                    .setFileId(item.fileId)
                    .setOffset(offset)
                    .setLength(length)
                    .build()
                ProtoFraming.writeFrame(out, header)

                context.contentResolver.openInputStream(item.uri)?.use { stream ->
                    if (offset > 0) {
                        var skipped = 0L
                        while (skipped < offset) {
                            val n = stream.skip(offset - skipped)
                            if (n <= 0) break
                            skipped += n
                        }
                    }
                    val buf = ByteArray(64 * 1024)
                    var remaining = length
                    while (remaining > 0 && scope.isActive) {
                        val read = stream.read(buf, 0, minOf(buf.size.toLong(), remaining).toInt())
                        if (read <= 0) break
                        out.write(buf, 0, read)
                        remaining -= read
                        totalSent += read
                        _state.value = _state.value.copy(bytesSent = totalSent)
                    }
                    out.flush()
                }

                val complete = FileComplete.parseFrom(ProtoFraming.readFrameBytes(input))
                if (!complete.verifiedOk) {
                    error("Xác thực SHA-256 thất bại cho ${item.relativePath}: ${complete.errorMessage}")
                }
            }
        }

        _state.value = FileTransferUiState(
            activeTransferId = null,
            completedFiles = items.size,
            totalFiles = items.size,
            bytesSent = totalBytes,
            totalBytes = totalBytes,
            inProgress = false,
            statusText = "Đã gửi thành công ${items.size} tệp (SHA-256 OK)",
        )
    }

    private fun collectTreeFiles(
        treeUri: Uri,
        parentDocId: String,
        prefix: String,
        out: MutableList<LocalFileItem>,
    ) {
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId)
        val projection = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
        )
        context.contentResolver.query(childrenUri, projection, null, null, null)?.use { cursor ->
            while (cursor.moveToNext()) {
                val docId = cursor.getString(0)
                val name = cursor.getString(1) ?: "file"
                val mime = cursor.getString(2) ?: ""
                val rel = if (prefix.isEmpty()) name else "$prefix/$name"
                if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                    collectTreeFiles(treeUri, docId, rel, out)
                } else {
                    val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId)
                    buildLocalFileItem("f-${out.size}", docUri, rel)?.let { out.add(it) }
                }
            }
        }
    }

    private fun buildLocalFileItem(fileId: String, uri: Uri, relativePath: String): LocalFileItem? {
        val digest = MessageDigest.getInstance("SHA-256")
        var total = 0L
        context.contentResolver.openInputStream(uri)?.use { stream ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = stream.read(buf)
                if (n <= 0) break
                digest.update(buf, 0, n)
                total += n
            }
        } ?: return null

        val sha = digest.digest().joinToString("") { "%02x".format(it) }
        return LocalFileItem(fileId, uri, relativePath, total, sha)
    }

    private fun resolveDisplayName(uri: Uri): String {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { c ->
                if (c.moveToFirst()) {
                    val name = c.getString(0)
                    if (!name.isNullOrBlank()) return name
                }
            }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "file_${System.currentTimeMillis()}"
    }
}
