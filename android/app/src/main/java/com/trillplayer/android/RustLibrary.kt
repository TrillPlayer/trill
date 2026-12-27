package com.trillplayer.android

import androidx.annotation.Keep

@Keep
internal class RustLibrary {
    external fun prepare()
    external fun run(host: String, mac: String, name: ByteArray): Int
    external fun stop()
    external fun updateRoute(host: String?)
    external fun deviceId(): Int
    /**
     * Sleep until the player hears from Trill, starts or ends a track, or
     * stops: until its count of those differs from [seen]. Returns the count.
     */
    external fun waitChange(seen: Int): Int
    /** Keep a copy of recent output for a visualiser (the TV's MilkDrop). */
    external fun tap(on: Boolean)
    /** Recent output as interleaved stereo; returns the frames copied. */
    external fun tapRead(out: FloatArray): Int
    /**
     * Let the server control the volume, with the app applying it to the
     * device's own volume (the TV, and through it an AVR). Set before [run].
     */
    external fun hostVolume(on: Boolean)
    /**
     * The downloads the player may play instead of streaming, one per line as
     * revision, MIME type and path separated by tabs. Set before [run] (so
     * Trill hears that the player keeps files), then on each change.
     */
    external fun localFiles(list: String)

    companion object {
        init {
            System.loadLibrary("trill_rust_player")
        }
    }
}
