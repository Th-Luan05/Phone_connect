package com.phoneconnect.storage

import android.content.Context
import android.media.MediaScannerConnection
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.util.Log
import com.google.protobuf.ByteString
import com.phoneconnect.data.AppPreferences
import com.phoneconnect.proto.v1.StorageRootInfo
import com.phoneconnect.proto.v1.StorageStatusUpdate
import com.phoneconnect.proto.v1.VfsEmptyResponse
import com.phoneconnect.proto.v1.VfsEntry
import com.phoneconnect.proto.v1.VfsErrorCode
import com.phoneconnect.proto.v1.VfsListDirResponse
import com.phoneconnect.proto.v1.VfsReadResponse
import com.phoneconnect.proto.v1.VfsRequest
import com.phoneconnect.proto.v1.VfsResponse
import com.phoneconnect.proto.v1.VfsStatFsResponse
import com.phoneconnect.proto.v1.VfsStatResponse
import com.phoneconnect.proto.v1.VfsWriteResponse
import java.io.File
import java.io.RandomAccessFile

class PhoneStorageVfsHandler(
    private val context: Context,
    private val prefs: AppPreferences,
) {
    data class StorageRoot(
        val name: String,
        val dir: File,
    )

    private sealed class ResolvedPath {
        data object VirtualRoot : ResolvedPath()
        data class RealFile(val root: StorageRoot, val file: File) : ResolvedPath()
    }

    fun hasAllFilesPermission(): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            true
        }
    }

    fun discoverRoots(): List<StorageRoot> {
        val result = mutableListOf<StorageRoot>()
        val seenPaths = mutableSetOf<String>()

        val primary = Environment.getExternalStorageDirectory()
        if (primary != null && primary.exists() && primary.isDirectory) {
            val canon = runCatching { primary.canonicalPath }.getOrDefault(primary.absolutePath)
            if (seenPaths.add(canon)) {
                result.add(StorageRoot("Internal Storage", primary))
            }
        }

        // Detect removable SD cards / secondary storage volumes via getExternalFilesDirs
        val extDirs = context.getExternalFilesDirs(null)
        var sdIndex = 0
        for (dir in extDirs) {
            if (dir == null) continue
            val path = dir.absolutePath
            val marker = "/Android/data/"
            val idx = path.indexOf(marker)
            if (idx <= 0) continue
            val volRoot = File(path.substring(0, idx))
            if (!volRoot.exists() || !volRoot.isDirectory) continue
            val canon = runCatching { volRoot.canonicalPath }.getOrDefault(volRoot.absolutePath)
            if (seenPaths.add(canon)) {
                sdIndex += 1
                val label = if (sdIndex == 1) "SD Card" else "SD Card $sdIndex"
                result.add(StorageRoot(label, volRoot))
            }
        }

        return result
    }

    fun buildStorageStatus(): StorageStatusUpdate {
        val granted = hasAllFilesPermission()
        val enabled = prefs.storageSharingEnabled
        val available = granted && enabled
        val readOnly = prefs.storageReadOnly

        val builder = StorageStatusUpdate.newBuilder()
            .setAvailable(available)
            .setReadOnly(readOnly)
            .setPermissionGranted(granted)

        if (available) {
            for (root in discoverRoots()) {
                val (total, avail) = queryStatFs(root.dir)
                builder.addRoots(
                    StorageRootInfo.newBuilder()
                        .setName(root.name)
                        .setTotalBytes(total)
                        .setAvailableBytes(avail)
                )
            }
        }

        return builder.build()
    }

    fun handleRequest(req: VfsRequest): VfsResponse {
        val reqId = req.requestId
        if (!prefs.storageSharingEnabled) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Chia sẻ bộ nhớ đang tắt trên điện thoại")
        }
        if (!hasAllFilesPermission()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Chưa cấp quyền All Files Access trên điện thoại")
        }

        return try {
            when (req.opCase) {
                VfsRequest.OpCase.STAT -> handleStat(reqId, req.stat.path)
                VfsRequest.OpCase.LIST_DIR -> handleListDir(reqId, req.listDir.path)
                VfsRequest.OpCase.READ -> handleRead(reqId, req.read.path, req.read.offset, req.read.length)
                VfsRequest.OpCase.WRITE -> handleWrite(
                    reqId,
                    req.write.path,
                    req.write.offset,
                    req.write.data.toByteArray(),
                    req.write.createIfMissing,
                    req.write.truncate,
                )
                VfsRequest.OpCase.CREATE -> handleCreate(reqId, req.create.path)
                VfsRequest.OpCase.TRUNCATE -> handleTruncate(reqId, req.truncate.path, req.truncate.sizeBytes)
                VfsRequest.OpCase.MKDIR -> handleMkdir(reqId, req.mkdir.path)
                VfsRequest.OpCase.RENAME -> handleRename(reqId, req.rename.fromPath, req.rename.toPath)
                VfsRequest.OpCase.DELETE -> handleDelete(reqId, req.delete.path, req.delete.recursive)
                VfsRequest.OpCase.STAT_FS -> handleStatFs(reqId, req.statFs.path)
                else -> errorResponse(reqId, VfsErrorCode.VFS_ERROR_INVALID_PATH, "Unsupported VFS op")
            }
        } catch (e: SecurityException) {
            errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, e.message ?: "Permission denied")
        } catch (e: Throwable) {
            Log.w(TAG, "VFS error for op ${req.opCase}: ${e.message}")
            errorResponse(reqId, VfsErrorCode.VFS_ERROR_IO, e.message ?: "I/O error")
        }
    }

    private fun handleStat(reqId: Long, rawPath: String): VfsResponse {
        val resolved = resolvePath(rawPath)
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_INVALID_PATH, "Invalid path: $rawPath")
        val entry = when (resolved) {
            ResolvedPath.VirtualRoot -> VfsEntry.newBuilder()
                .setName("")
                .setIsDir(true)
                .setSizeBytes(0L)
                .setModifiedMs(System.currentTimeMillis())
                .setReadOnly(true)
                .build()
            is ResolvedPath.RealFile -> {
                if (!resolved.file.exists()) {
                    return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "Not found")
                }
                fileToEntry(resolved.file)
            }
        }
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setStat(VfsStatResponse.newBuilder().setEntry(entry))
            .build()
    }

    private fun handleListDir(reqId: Long, rawPath: String): VfsResponse {
        val resolved = resolvePath(rawPath)
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_INVALID_PATH, "Invalid path")
        val listBuilder = VfsListDirResponse.newBuilder()
        when (resolved) {
            ResolvedPath.VirtualRoot -> {
                for (root in discoverRoots()) {
                    listBuilder.addEntries(
                        VfsEntry.newBuilder()
                            .setName(root.name)
                            .setIsDir(true)
                            .setSizeBytes(0L)
                            .setModifiedMs(root.dir.lastModified().coerceAtLeast(0L))
                            .setReadOnly(prefs.storageReadOnly)
                    )
                }
            }
            is ResolvedPath.RealFile -> {
                val dir = resolved.file
                if (!dir.exists()) {
                    return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "Directory not found")
                }
                if (!dir.isDirectory) {
                    return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_A_DIRECTORY, "Not a directory")
                }
                val children = dir.listFiles() ?: emptyArray()
                children
                    .sortedWith(compareBy<File>({ !it.isDirectory }, { it.name.lowercase() }))
                    .forEach { child ->
                        runCatching { listBuilder.addEntries(fileToEntry(child)) }
                    }
            }
        }
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setListDir(listBuilder)
            .build()
    }

    private fun handleRead(reqId: Long, rawPath: String, offset: Long, length: Int): VfsResponse {
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IS_A_DIRECTORY, "Cannot read root")
        val file = resolved.file
        if (!file.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "File not found")
        }
        if (file.isDirectory) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IS_A_DIRECTORY, "Is a directory")
        }

        val clampedLen = length.coerceIn(0, MAX_VFS_CHUNK_BYTES)
        val fileLen = file.length()
        if (offset < 0 || offset >= fileLen || clampedLen == 0) {
            return VfsResponse.newBuilder()
                .setRequestId(reqId)
                .setError(VfsErrorCode.VFS_ERROR_NONE)
                .setRead(VfsReadResponse.newBuilder().setData(ByteString.EMPTY).setEof(true))
                .build()
        }

        val toRead = minOf(clampedLen.toLong(), fileLen - offset).toInt()
        val buf = ByteArray(toRead)
        var totalRead = 0
        RandomAccessFile(file, "r").use { raf ->
            raf.seek(offset)
            while (totalRead < toRead) {
                val n = raf.read(buf, totalRead, toRead - totalRead)
                if (n <= 0) break
                totalRead += n
            }
        }
        val eof = (offset + totalRead) >= fileLen
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setRead(
                VfsReadResponse.newBuilder()
                    .setData(ByteString.copyFrom(buf, 0, totalRead))
                    .setEof(eof)
            )
            .build()
    }

    private fun handleWrite(
        reqId: Long,
        rawPath: String,
        offset: Long,
        data: ByteArray,
        createIfMissing: Boolean,
        truncate: Boolean,
    ): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot write to virtual root")
        val file = resolved.file
        if (file.exists() && file.isDirectory) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IS_A_DIRECTORY, "Is a directory")
        }
        if (!file.exists()) {
            if (!createIfMissing) {
                return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "File does not exist")
            }
            file.parentFile?.mkdirs()
            file.createNewFile()
        }

        RandomAccessFile(file, "rw").use { raf ->
            if (truncate) {
                raf.setLength(0L)
            }
            raf.seek(offset.coerceAtLeast(0L))
            if (data.isNotEmpty()) {
                raf.write(data)
            }
        }
        notifyMediaScanner(file)

        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setWrite(VfsWriteResponse.newBuilder().setBytesWritten(data.size))
            .build()
    }

    private fun handleCreate(reqId: Long, rawPath: String): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot create in virtual root")
        val file = resolved.file
        if (file.exists()) {
            if (file.isDirectory) {
                return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IS_A_DIRECTORY, "Directory exists")
            }
        } else {
            file.parentFile?.mkdirs()
            if (!file.createNewFile()) {
                return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IO, "Failed to create file")
            }
            notifyMediaScanner(file)
        }
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setStat(VfsStatResponse.newBuilder().setEntry(fileToEntry(file)))
            .build()
    }

    private fun handleTruncate(reqId: Long, rawPath: String, sizeBytes: Long): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot truncate root")
        val file = resolved.file
        if (!file.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "File not found")
        }
        if (file.isDirectory) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IS_A_DIRECTORY, "Is a directory")
        }
        RandomAccessFile(file, "rw").use { raf ->
            raf.setLength(sizeBytes.coerceAtLeast(0L))
        }
        notifyMediaScanner(file)
        return okEmpty(reqId)
    }

    private fun handleMkdir(reqId: Long, rawPath: String): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot mkdir in virtual root")
        val dir = resolved.file
        if (dir.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_ALREADY_EXISTS, "Already exists")
        }
        val parent = dir.parentFile
        if (parent == null || !parent.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "Parent directory does not exist")
        }
        if (!dir.mkdir()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IO, "Failed to create directory")
        }
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setStat(VfsStatResponse.newBuilder().setEntry(fileToEntry(dir)))
            .build()
    }

    private fun handleRename(reqId: Long, fromRaw: String, toRaw: String): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val from = resolvePath(fromRaw) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot rename root")
        val to = resolvePath(toRaw) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot rename to root")

        if (!from.file.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "Source not found")
        }
        // Prevent renaming a storage root itself
        if (from.file.canonicalPath == from.root.dir.canonicalPath) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot rename storage root")
        }

        if (to.file.exists() && to.file.isFile) {
            to.file.delete()
        }
        to.file.parentFile?.mkdirs()

        val moved = from.file.renameTo(to.file)
        if (!moved) {
            // Cross-volume fallback (e.g., Internal Storage <-> SD Card)
            val copied = runCatching {
                from.file.copyRecursively(to.file, overwrite = true) && from.file.deleteRecursively()
            }.getOrDefault(false)
            if (!copied) {
                return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IO, "Failed to move/rename item")
            }
        }
        notifyMediaScanner(from.file)
        notifyMediaScanner(to.file)
        return okEmpty(reqId)
    }

    private fun handleDelete(reqId: Long, rawPath: String, recursive: Boolean): VfsResponse {
        if (prefs.storageReadOnly) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_READ_ONLY, "Storage is in Read-Only mode")
        }
        val resolved = resolvePath(rawPath) as? ResolvedPath.RealFile
            ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot delete virtual root")
        val target = resolved.file
        if (!target.exists()) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "Not found")
        }
        if (target.canonicalPath == resolved.root.dir.canonicalPath) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_PERMISSION_DENIED, "Cannot delete storage root")
        }
        if (target.isDirectory && !recursive) {
            val kids = target.listFiles()
            if (kids != null && kids.isNotEmpty()) {
                return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_EMPTY, "Directory not empty")
            }
        }
        val deleted = if (target.isDirectory && recursive) {
            target.deleteRecursively()
        } else {
            target.delete()
        }
        if (!deleted) {
            return errorResponse(reqId, VfsErrorCode.VFS_ERROR_IO, "Failed to delete")
        }
        notifyMediaScanner(target)
        return okEmpty(reqId)
    }

    private fun handleStatFs(reqId: Long, rawPath: String): VfsResponse {
        val roots = discoverRoots()
        val targetDir = when (val resolved = resolvePath(rawPath)) {
            is ResolvedPath.RealFile -> resolved.root.dir
            else -> roots.firstOrNull()?.dir
        } ?: return errorResponse(reqId, VfsErrorCode.VFS_ERROR_NOT_FOUND, "No storage roots")

        val (total, avail) = queryStatFs(targetDir)
        return VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setStatFs(
                VfsStatFsResponse.newBuilder()
                    .setTotalBytes(total)
                    .setAvailableBytes(avail)
            )
            .build()
    }

    private fun resolvePath(rawPath: String): ResolvedPath? {
        if (rawPath.contains('\u0000')) return null
        val normalized = rawPath.replace('\\', '/').trim('/')
        val segments = if (normalized.isEmpty()) emptyList() else normalized.split('/').filter { it.isNotEmpty() }
        if (segments.any { it == "." || it == ".." }) return null

        val roots = discoverRoots()
        if (roots.isEmpty()) return null

        // Single storage root (Internal Storage only): mount directly at '/' for zero extra click in Dolphin!
        if (roots.size == 1) {
            val root = roots[0]
            if (segments.isEmpty()) {
                return ResolvedPath.RealFile(root, root.dir)
            }
            return resolveInsideRoot(root, segments)
        }

        // Multiple storage roots (Internal Storage + SD Card): top-level '/' lists each volume
        if (segments.isEmpty()) {
            return ResolvedPath.VirtualRoot
        }
        val volumeName = segments[0]
        val root = roots.firstOrNull { it.name == volumeName } ?: return null
        val subSegments = segments.drop(1)
        if (subSegments.isEmpty()) {
            return ResolvedPath.RealFile(root, root.dir)
        }
        return resolveInsideRoot(root, subSegments)
    }

    private fun resolveInsideRoot(root: StorageRoot, subSegments: List<String>): ResolvedPath.RealFile? {
        val rootCanon = runCatching { root.dir.canonicalPath }.getOrNull() ?: return null
        var current = root.dir
        for (seg in subSegments) {
            current = File(current, seg)
        }
        val targetCanon = runCatching { current.canonicalPath }.getOrNull() ?: return null
        if (targetCanon != rootCanon && !targetCanon.startsWith("$rootCanon/")) {
            return null
        }
        return ResolvedPath.RealFile(root, current)
    }

    private fun fileToEntry(file: File): VfsEntry {
        return VfsEntry.newBuilder()
            .setName(file.name)
            .setIsDir(file.isDirectory)
            .setSizeBytes(if (file.isDirectory) 0L else file.length().coerceAtLeast(0L))
            .setModifiedMs(file.lastModified().coerceAtLeast(0L))
            .setReadOnly(prefs.storageReadOnly || !file.canWrite())
            .build()
    }

    private fun queryStatFs(dir: File): Pair<Long, Long> {
        return runCatching {
            val stat = StatFs(dir.absolutePath)
            stat.totalBytes to stat.availableBytes
        }.getOrDefault(0L to 0L)
    }

    private fun notifyMediaScanner(file: File) {
        runCatching {
            MediaScannerConnection.scanFile(context, arrayOf(file.absolutePath), null, null)
        }
    }

    private fun okEmpty(reqId: Long): VfsResponse =
        VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(VfsErrorCode.VFS_ERROR_NONE)
            .setEmpty(VfsEmptyResponse.getDefaultInstance())
            .build()

    private fun errorResponse(reqId: Long, code: VfsErrorCode, msg: String): VfsResponse =
        VfsResponse.newBuilder()
            .setRequestId(reqId)
            .setError(code)
            .setErrorMessage(msg)
            .build()

    companion object {
        private const val TAG = "PhoneStorageVfsHandler"
        private const val MAX_VFS_CHUNK_BYTES = 1024 * 1024 // 1 MB per RPC chunk
    }
}
