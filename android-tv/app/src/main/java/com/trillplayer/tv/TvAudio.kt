package com.trillplayer.tv

import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.media.MediaCodecList
import android.os.Build

internal object TvAudio {
    val attributes: AudioAttributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build()

    private data class Codec(val encoding: Int, val name: String, val mime: String)

    private val codecs = buildList {
      addAll(listOf(
        Codec(AudioFormat.ENCODING_AC3, "Dolby Digital", "audio/ac3"),
        Codec(AudioFormat.ENCODING_E_AC3, "Dolby Digital Plus", "audio/eac3"),
        Codec(AudioFormat.ENCODING_E_AC3_JOC, "Dolby Atmos (DD+)", "audio/eac3-joc"),
        Codec(AudioFormat.ENCODING_DOLBY_TRUEHD, "Dolby TrueHD", "audio/true-hd"),
        Codec(AudioFormat.ENCODING_AC4, "Dolby AC-4", "audio/ac4"),
        Codec(AudioFormat.ENCODING_DTS, "DTS", "audio/vnd.dts"),
        Codec(AudioFormat.ENCODING_DTS_HD, "DTS-HD", "audio/vnd.dts.hd"),
        Codec(AudioFormat.ENCODING_AAC_LC, "AAC", "audio/mp4a-latm"),
      ))
      if (Build.VERSION.SDK_INT >= 31) {
          @Suppress("DEPRECATION")
          add(Codec(AudioFormat.ENCODING_DTS_UHD, "DTS:X", "audio/vnd.dts.uhd"))
      }
      if (Build.VERSION.SDK_INT >= 30) add(Codec(AudioFormat.ENCODING_OPUS, "Opus", "audio/opus"))
    }

    data class Report(val route: String, val direct: List<String>, val advertised: List<String>, val decoded: List<String>)

    fun inspect(manager: AudioManager, activeId: Int): Report {
        val connected = manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
        val actual = connected.firstOrNull { activeId > 0 && it.id == activeId }
        val selected = if (Build.VERSION.SDK_INT >= 33) manager.getAudioDevicesForAttributes(attributes) else emptyList()
        val current = selected.ifEmpty { listOfNotNull(actual) }
        val route = current.joinToString { device ->
            when (device.type) {
                AudioDeviceInfo.TYPE_HDMI -> "HDMI"
                AudioDeviceInfo.TYPE_HDMI_ARC -> "HDMI ARC"
                AudioDeviceInfo.TYPE_HDMI_EARC -> "HDMI eARC"
                AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "TV speakers"
                else -> device.productName.toString()
            }
        }.ifBlank { "Android default · active route is reported when audio starts" }

        val endpoints = current.ifEmpty { connected.filter(::isHdmi) }
        val advertised = endpoints.flatMap { it.encodings.toList() }.toSet()
        val direct = if (Build.VERSION.SDK_INT >= 33) {
            val profiles = manager.getDirectProfilesForAttributes(attributes)
            codecs.filter { codec ->
                profiles.filter { it.format == codec.encoding }.any { profile ->
                    val sampleRates = profile.sampleRates.toList().ifEmpty { listOf(48_000) }
                    val masks = profile.channelMasks.toList().ifEmpty { listOf(AudioFormat.CHANNEL_OUT_5POINT1, AudioFormat.CHANNEL_OUT_STEREO) }
                    sampleRates.any { rate -> masks.any { mask ->
                        runCatching {
                            AudioManager.getDirectPlaybackSupport(format(codec, rate, mask), attributes) and
                                AudioManager.DIRECT_PLAYBACK_BITSTREAM_SUPPORTED != 0
                        }.getOrDefault(false)
                    } }
                }
            }
        } else if (Build.VERSION.SDK_INT >= 29 && current.any(::isHdmi)) {
            // Older systems expose a boolean for direct playback. Combine it
            // with the current HDMI device's own supported encodings.
            codecs.filter { codec -> codec.encoding in advertised &&
                listOf(AudioFormat.CHANNEL_OUT_5POINT1, AudioFormat.CHANNEL_OUT_STEREO).any { mask ->
                    runCatching {
                        AudioTrack.isDirectPlaybackSupported(format(codec, 48_000, mask), attributes)
                    }.getOrDefault(false)
                }
            }
        } else emptyList()
        val decoderTypes = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
            .filterNot { it.isEncoder }.flatMap { it.supportedTypes.asList() }.toSet()
        return Report(route, direct.map { it.name },
            codecs.filter { it.encoding in advertised }.map { it.name },
            codecs.filter { it.mime in decoderTypes }.map { it.name })
    }

    private fun isHdmi(device: AudioDeviceInfo): Boolean =
        device.type == AudioDeviceInfo.TYPE_HDMI || device.type == AudioDeviceInfo.TYPE_HDMI_ARC
            || Build.VERSION.SDK_INT >= 31 && device.type == AudioDeviceInfo.TYPE_HDMI_EARC

    private fun format(codec: Codec, rate: Int, channels: Int): AudioFormat =
        AudioFormat.Builder().setEncoding(codec.encoding).setSampleRate(rate).setChannelMask(channels).build()
}
