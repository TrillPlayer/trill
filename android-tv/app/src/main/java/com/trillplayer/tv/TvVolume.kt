package com.trillplayer.tv

import android.media.AudioManager
import kotlin.math.abs
import kotlin.math.roundToInt
import kotlin.math.sign

/**
 * Trill's volume for the TV, passed on to the TV's music volume. With an AVR
 * on HDMI-CEC the TV turns that into volume steps on the AVR, so this works
 * in steps from the last level rather than setting an absolute one.
 *
 * When the TV first reports in, its own level goes to Trill (the AVR stays
 * where it is). After that Trill's changes move the TV, and the remote's
 * volume buttons move Trill.
 */
internal class TvVolume {
    /** Trill's level as last seen or sent, 0 to 100; null until in step. */
    private var level: Int? = null
    private var muted = false
    /** A TV level we set ourselves, so its broadcast isn't sent back. */
    private var applied: Int? = null

    private fun percent(audio: AudioManager): Int {
        val max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        return (100.0 * audio.getStreamVolume(AudioManager.STREAM_MUSIC) / max).roundToInt()
    }

    /** Trill's status said [reported] ("mixer volume", negative when muted). Returns a level to send back. */
    fun server(audio: AudioManager, reported: Int): Int? {
        if (reported == Int.MIN_VALUE) return null
        val known = level
        if (known == null) {
            // First sight: Trill takes the TV's level, unless the TV can't say.
            if (audio.isVolumeFixed) { level = abs(reported); muted = reported < 0; return null }
            val tv = percent(audio)
            level = tv
            muted = audio.isStreamMute(AudioManager.STREAM_MUSIC)
            return tv.takeIf { it != abs(reported) }
        }
        val want = abs(reported)
        val mute = reported < 0 || (reported == 0 && muted)
        if (mute != muted) {
            muted = mute
            audio.adjustStreamVolume(AudioManager.STREAM_MUSIC,
                if (mute) AudioManager.ADJUST_MUTE else AudioManager.ADJUST_UNMUTE, AudioManager.FLAG_SHOW_UI)
        }
        if (want == known) return null
        level = want
        val max = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        if (audio.isVolumeFixed) {
            // Only steps reach the AVR: one per step of the TV's scale, at most 20 at a time.
            val steps = ((want - known) * max / 100.0).roundToInt().coerceIn(-20, 20)
            repeat(abs(steps)) {
                audio.adjustStreamVolume(AudioManager.STREAM_MUSIC,
                    if (steps.sign > 0) AudioManager.ADJUST_RAISE else AudioManager.ADJUST_LOWER, if (it == 0) AudioManager.FLAG_SHOW_UI else 0)
            }
        } else {
            val index = (want * max / 100.0).roundToInt().coerceIn(0, max)
            applied = index
            audio.setStreamVolume(AudioManager.STREAM_MUSIC, index, AudioManager.FLAG_SHOW_UI)
        }
        return null
    }

    /** The TV's volume changed. Returns the level to send to Trill, if it is news. */
    fun local(audio: AudioManager): Int? {
        if (level == null || audio.isVolumeFixed) return null
        val index = audio.getStreamVolume(AudioManager.STREAM_MUSIC)
        if (applied == index) { applied = null; return null }
        applied = null
        val tv = percent(audio)
        if (tv == level) return null
        level = tv
        return tv
    }
}
