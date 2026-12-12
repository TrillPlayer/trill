package com.trillplayer.tv

import android.view.KeyEvent

internal enum class TvMediaKey(val direction: Int, vararg val command: Any) {
    TOGGLE(0, "pause"),
    PREVIOUS(-1, "playlist", "index", "-1"),
    NEXT(1, "playlist", "index", "+1");

    fun target(position: Double, duration: Double, delta: Double): Double =
        (position + delta).coerceIn(0.0, (duration - 0.1).coerceAtLeast(0.0))

    companion object {
        fun playsSelection(keyCode: Int): Boolean =
            keyCode == KeyEvent.KEYCODE_MEDIA_PLAY || keyCode == KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE

        fun from(keyCode: Int): TvMediaKey? = when (keyCode) {
            KeyEvent.KEYCODE_MEDIA_PLAY, KeyEvent.KEYCODE_MEDIA_PAUSE,
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> TOGGLE
            KeyEvent.KEYCODE_MEDIA_PREVIOUS, KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD,
            KeyEvent.KEYCODE_MEDIA_REWIND -> PREVIOUS
            KeyEvent.KEYCODE_MEDIA_NEXT, KeyEvent.KEYCODE_MEDIA_SKIP_FORWARD,
            KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> NEXT
            else -> null
        }
    }
}

internal class TvMediaPress {
    private var key: TvMediaKey? = null
    private var downAt = 0L
    private var longPress = false

    fun clear() {
        key = null
        longPress = false
    }

    private fun delta(media: TvMediaKey, heldMs: Long, marked: Boolean): Double? {
        if (!marked && heldMs < 500) return null
        return media.direction * (10.0 + (heldMs - 500).coerceAtLeast(0) / 50.0)
    }

    fun preview(now: Long): Double? = key?.let { delta(it, now - downAt, longPress) }

    fun dispatch(event: KeyEvent, media: TvMediaKey, run: (TvMediaKey, Double?) -> Unit) {
        when (event.action) {
            KeyEvent.ACTION_DOWN -> {
                if (event.repeatCount == 0) {
                    if (media.direction == 0) {
                        clear()
                        run(media, null)
                    } else {
                        key = media
                        downAt = event.downTime
                        longPress = false
                    }
                } else if (key == media && event.isLongPress) {
                    longPress = true
                }
            }
            KeyEvent.ACTION_UP -> if (media.direction != 0) {
                val offset = delta(media, event.eventTime - event.downTime, key == media && longPress)
                clear()
                if (!event.isCanceled) run(media, offset)
            }
        }
    }
}
