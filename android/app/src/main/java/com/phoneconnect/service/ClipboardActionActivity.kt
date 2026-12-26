package com.phoneconnect.service

import android.app.Activity
import android.content.ClipboardManager
import android.content.Context
import android.os.Bundle
import android.widget.Toast
import com.phoneconnect.PhoneConnectApp

/**
 * Translucent helper activity used by the Persistent Notification Action and
 * Quick Settings Tile. Android 12+ blocks background clipboard reads, so briefly
 * acquiring window focus here allows reading the clipboard cleanly and sending it to PC.
 */
class ClipboardActionActivity : Activity() {
    private var handled = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || handled) return
        handled = true

        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val text = cm?.primaryClip?.takeIf { it.itemCount > 0 }
            ?.getItemAt(0)?.coerceToText(this)?.toString()

        if (text.isNullOrEmpty()) {
            Toast.makeText(this, "Clipboard đang trống", Toast.LENGTH_SHORT).show()
        } else {
            val app = application as PhoneConnectApp
            app.controlClient.sendClipboardText(text)
            Toast.makeText(this, "Đã gửi Clipboard sang PC", Toast.LENGTH_SHORT).show()
        }
        finish()
    }
}
