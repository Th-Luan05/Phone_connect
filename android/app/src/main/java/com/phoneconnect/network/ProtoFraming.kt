package com.phoneconnect.network

import com.google.protobuf.MessageLite
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException

object ProtoFraming {
    const val MAX_CONTROL_FRAME_BYTES = 4 * 1024 * 1024 // 4 MB

    @Throws(IOException::class)
    fun writeFrame(out: DataOutputStream, message: MessageLite) {
        val payload = message.toByteArray()
        if (payload.size > MAX_CONTROL_FRAME_BYTES) {
            throw IOException("Frame too large: ${payload.size}")
        }
        out.writeInt(payload.size) // 4-byte big-endian
        out.write(payload)
        out.flush()
    }

    @Throws(IOException::class)
    fun readFrameBytes(input: DataInputStream): ByteArray {
        val len = input.readInt()
        if (len < 0 || len > MAX_CONTROL_FRAME_BYTES) {
            throw IOException("Invalid frame length: $len")
        }
        val buf = ByteArray(len)
        input.readFully(buf)
        return buf
    }
}
