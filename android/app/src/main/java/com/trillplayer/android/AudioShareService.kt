package com.trillplayer.android

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.widget.Toast
import androidx.annotation.RequiresApi
import kotlin.concurrent.thread
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString.Companion.toByteString
import org.json.JSONObject

/** Audio-only projection. No display, microphone input, audio focus or files. */
@RequiresApi(29)
class AudioShareService : Service() {
    companion object {
        private const val CHANNEL = "phone-audio"
        private const val NOTIFICATION = 4916
        @Volatile var room: String? = null
            private set
    }

    private val main = Handler(Looper.getMainLooper())
    private var projection: MediaProjection? = null
    private var socket: WebSocket? = null
    private var recorder: AudioRecord? = null
    private var playing = false
    @Volatile private var stopped = false
    private val revoked = object : MediaProjection.Callback() {
        override fun onStop() = finish()
    }

    private fun notification(text: String): Notification {
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        val stop = PendingIntent.getService(this, 0, Intent(this, AudioShareService::class.java).setAction("stop"), flags)
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP), flags)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle("Phone audio → $room")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .addAction(Notification.Action.Builder(null, "Stop sharing", stop).build())
            .apply { if (Build.VERSION.SDK_INT >= 31) setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE) }
            .build()
    }

    override fun onBind(intent: Intent?) = null

    @Suppress("DEPRECATION")
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null || intent.action == "stop") {
            finish()
            return START_NOT_STICKY
        }
        if (projection != null || stopped) return START_NOT_STICKY
        try {
            val target = JSONObject(requireNotNull(intent.getStringExtra("room")))
            val grant = requireNotNull(intent.getParcelableExtra<Intent>("grant"))
            room = target.getString("name")
            getSystemService(NotificationManager::class.java).createNotificationChannel(
                NotificationChannel(CHANNEL, "Phone audio sharing", NotificationManager.IMPORTANCE_LOW))
            startForeground(NOTIFICATION, notification("Connecting…"), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
            val session = checkNotNull(getSystemService(MediaProjectionManager::class.java)
                .getMediaProjection(Activity.RESULT_OK, grant))
            projection = session
            session.registerCallback(revoked, main)
            val api = TrillConnection(applicationContext)
            val account = checkNotNull(api.account)
            check(account.key == intent.getStringExtra("account"))
            socket = api.shareSocket(account, target, listener)
            main.postDelayed({ if (recorder == null) finish("Trill didn’t respond") }, 12_000)
        } catch (_: Exception) {
            finish("Couldn’t start audio sharing. Check your connection and permissions.")
        }
        return START_NOT_STICKY
    }

    private val listener = object : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            main.post {
                if (stopped || socket !== webSocket) return@post
                try {
                    if (text == "playing") {
                        playing = true
                        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification("Sharing media audio"))
                    } else {
                        val ready = JSONObject(text)
                        startCapture(webSocket, ready.getInt("rate"), ready.getInt("bytes"))
                    }
                } catch (_: Exception) {
                    finish("Android couldn’t capture media playback")
                }
            }
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            main.post { finish() }
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            main.post {
                finish(when (response?.code) {
                    401, 403 -> "Sign in to Trill on your home network"
                    409 -> "Player unavailable or group changed. Choose a player again."
                    else -> if (playing) "Phone audio sharing ended" else "Couldn’t connect to that player"
                })
            }
        }
    }

    private fun startCapture(ws: WebSocket, rate: Int, size: Int) {
        check(recorder == null && rate in listOf(44100, 48000) && size == rate / 50 * 4)
        check(checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
        val capture = AudioPlaybackCaptureConfiguration.Builder(checkNotNull(projection))
            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
            .addMatchingUsage(AudioAttributes.USAGE_GAME)
            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
            .excludeUid(Process.myUid())
            .build()
        val format = AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(rate).setChannelMask(AudioFormat.CHANNEL_IN_STEREO).build()
        val minSize = AudioRecord.getMinBufferSize(rate, format.channelMask, format.encoding)
        check(minSize > 0)
        val audio = AudioRecord.Builder().setAudioFormat(format)
            .setAudioPlaybackCaptureConfig(capture).setBufferSizeInBytes(maxOf(size * 6, minSize)).build()
        recorder = audio
        try {
            audio.startRecording()
            check(audio.recordingState == AudioRecord.RECORDSTATE_RECORDING)
        } catch (e: Exception) {
            audio.release()
            recorder = null
            throw e
        }
        thread(name = "Trill playback capture") {
            val buffer = ByteArray(size)
            try {
                Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
                while (!stopped) {
                    var offset = 0
                    while (offset < size && !stopped) {
                        val read = audio.read(buffer, offset, size - offset, AudioRecord.READ_BLOCKING)
                        check(read > 0)
                        offset += read
                    }
                    if (stopped) break
                    // Never accumulate stale audio on a slow connection.
                    check(ws.queueSize() < size * 25L && ws.send(buffer.toByteString()))
                }
            } catch (_: Exception) {
                main.post { finish("Audio sharing stopped. Check your connection.") }
            } finally {
                audio.release()
            }
        }
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification("Play media in another app"))
        Toast.makeText(this, "Play media in another app to start sharing", Toast.LENGTH_LONG).show()
        main.postDelayed({
            if (!playing) finish("No audio received. Some apps block audio sharing.")
        }, 45_000)
    }

    private fun finish(message: String? = null) {
        if (stopped) return
        shutdown()
        if (message != null) Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        stopSelf()
    }

    private fun shutdown() {
        stopped = true
        main.removeCallbacksAndMessages(null)
        room = null
        try {
            recorder?.stop()
        } catch (_: IllegalStateException) {
            // The capture thread already released the recorder.
        }
        socket?.close(1000, "Stopped")
        projection?.unregisterCallback(revoked)
        projection?.stop()
        stopForeground(STOP_FOREGROUND_REMOVE)
    }

    override fun onDestroy() {
        if (!stopped) shutdown()
        super.onDestroy()
    }
}
