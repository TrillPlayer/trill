package com.trillplayer.android

import androidx.annotation.Keep

@Keep
internal class RustLibrary {
    external fun prepare()
    external fun run(host: String, mac: String, name: ByteArray): Int
    external fun stop()
    external fun updateRoute(host: String?)
    external fun deviceId(): Int
    /** Keep a copy of recent output for a visualiser (the TV's MilkDrop). */
    external fun tap(on: Boolean)
    /** Recent output as interleaved stereo; returns the frames copied. */
    external fun tapRead(out: FloatArray): Int

    companion object {
        init {
            System.loadLibrary("trill_rust_player")
        }
    }
}
