package com.trillplayer.tv

import android.content.Context
import android.media.session.MediaSession
import com.trillplayer.android.TrillConnection
import kotlinx.coroutines.CoroutineScope

// Google's Cast library is proprietary, so this build leaves it out and
// Chromecast uses Trill's web receiver. Match the play version of this file.

@Suppress("UNUSED_PARAMETER")
internal fun initCast(context: Context) = Unit

@Suppress("UNUSED_PARAMETER")
internal class TvCast(connection: TrillConnection, scope: CoroutineScope) {
    fun start(session: MediaSession) = Unit
    fun stop() = Unit
}
