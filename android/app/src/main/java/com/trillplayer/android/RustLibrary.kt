package com.trillplayer.android

import androidx.annotation.Keep

@Keep
internal class RustLibrary {
    external fun prepare()
    external fun run(host: String, mac: String, name: ByteArray): Int
    external fun stop()
    external fun updateRoute(host: String?)
    external fun deviceId(): Int

    companion object {
        init {
            System.loadLibrary("trill_rust_player")
        }
    }
}
