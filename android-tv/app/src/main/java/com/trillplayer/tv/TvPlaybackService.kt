package com.trillplayer.tv

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import android.provider.Settings
import android.view.KeyEvent
import androidx.core.content.IntentCompat
import java.util.concurrent.Executors
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import com.trillplayer.android.Account
import com.trillplayer.android.RustLibrary
import com.trillplayer.android.TrillConnection

internal class TvPlaybackService : Service() {
    private val scope = CoroutineScope(Dispatchers.Main + SupervisorJob())
    private val output = Executors.newSingleThreadExecutor()
    private lateinit var connection: TrillConnection
    private lateinit var session: MediaSession
    private val cast by lazy { TvCast(connection, scope) }
    private lateinit var audio: AudioManager
    private lateinit var connectivity: ConnectivityManager
    private lateinit var focus: AudioFocusRequest
    private var focused = false
    private var library: RustLibrary? = null
    private var route: Pair<Network, String>? = null
    private var started = false
    /** Set when the service is meant to stop; until then the player restarts if it drops. */
    @Volatile private var stopping = false
    private var playing = false
    private val mediaPress = TvMediaPress()
    private var shownTitle: Pair<String, String>? = null
    private val volume = TvVolume()
    /** The remote's volume buttons (the TV, or the AVR through it): tell Trill. */
    private val volumeChanged = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.getIntExtra(EXTRA_STREAM, -1) != AudioManager.STREAM_MUSIC) return
            volume.local(audio)?.let { command("mixer", "volume", it) }
        }
    }

    override fun onBind(intent: Intent): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        connection = TrillConnection(this)
        connectivity = getSystemService(ConnectivityManager::class.java)
        audio = getSystemService(AudioManager::class.java)
        registerReceiver(volumeChanged, IntentFilter(VOLUME_CHANGED))
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, "Trill playback", NotificationManager.IMPORTANCE_LOW),
        )
        session = MediaSession(this, "Trill TV").apply {
            setSessionActivity(openApp())
            setCallback(object : MediaSession.Callback() {
                override fun onMediaButtonEvent(mediaButtonIntent: Intent): Boolean {
                    val event = IntentCompat.getParcelableExtra(mediaButtonIntent, Intent.EXTRA_KEY_EVENT, KeyEvent::class.java)
                    val media = event?.let { TvMediaKey.from(it.keyCode) }
                    if (event == null || media == null) return super.onMediaButtonEvent(mediaButtonIntent)
                    if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0
                        && TvMediaKey.playsSelection(event.keyCode) && playFocusedAlbum?.invoke() == true
                    ) return true
                    mediaPress.dispatch(event, media) { key, delta ->
                        if (delta == null) command(*key.command) else seekFromRemote(key, delta)
                    }
                    return true
                }

                override fun onPlay() {
                    if (playFocusedAlbum?.invoke() != true) command("play")
                }
                override fun onPause() = command("pause", 1)
                override fun onStop() = command("stop")
                override fun onSkipToNext() = command(*TvMediaKey.NEXT.command)
                override fun onFastForward() = onSkipToNext()
                override fun onSkipToPrevious() = command(*TvMediaKey.PREVIOUS.command)
                override fun onRewind() = onSkipToPrevious()
                override fun onSeekTo(pos: Long) = command("time", pos / 1000.0)
            })
        }
        focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(TvAudio.attributes)
            .setOnAudioFocusChangeListener { change ->
                if (change == AudioManager.AUDIOFOCUS_LOSS || change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                    command("pause", 1)
                }
            }.build()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) {
            stopping = true
            stopSelf()
            return START_NOT_STICKY
        }
        if (!started) {
            startForeground(NOTIFICATION, notification("Trill", "Connecting to your server"))
            started = true
            scope.launch { run() }
        }
        activeService = this
        updateReceiver()
        return START_NOT_STICKY
    }

    // SlimProto stays connected in the background. Release the Cast session
    // when idle so a later launch registers a fresh Android receiver.
    private fun updateReceiver() {
        if (visible || playing) cast.start(session) else cast.stop()
    }

    private suspend fun run() {
        val account = connection.account ?: run { stopSelf(); return }
        val initial = withContext(Dispatchers.IO) { runCatching { connection.homeAddress(account.server) }.getOrNull() }
        if (initial == null || !connectivity.bindProcessToNetwork(initial.first)) {
            stopSelf()
            return
        }
        route = initial
        val rust = try { RustLibrary() } catch (_: LinkageError) { stopSelf(); return }
        library = rust
        rust.prepare()
        rust.hostVolume(true)
        rust.updateRoute(initial.second)
        val id = connection.playerId
        val name = deviceName()
        // The player ends when the TV's audio output goes away (standby, an
        // HDMI change) or the connection drops: start it again, with the
        // route as it is now, until the service is meant to stop.
        output.execute {
            var host = initial.second
            while (!stopping) {
                rust.run(host, id, name)
                if (stopping) break
                Thread.sleep(2_000)
                if (stopping) break
                rust.prepare()
                host = route?.second ?: continue
                rust.updateRoute(host)
            }
            scope.launch { stopSelf() }
        }

        while (connection.account == account) {
            val network = withContext(Dispatchers.IO) { runCatching { connection.homeAddress(account.server) }.getOrNull() }
            if (network != route) {
                val host = if (network != null && connectivity.bindProcessToNetwork(network.first)) {
                    route = network
                    network.second
                } else {
                    route = null
                    connectivity.bindProcessToNetwork(null)
                    null
                }
                rust.updateRoute(host)
            }
            audioDevice = rust.deviceId()
            if (route != null) {
                readStatus(account, id)?.takeIf { it.optInt("player_connected") == 1 }?.let(::showStatus)
            }
            delay(if (playing) 900 else 2_000)
        }
        stopSelf()
    }

    private fun deviceName(): ByteArray {
        val configured = runCatching { Settings.Global.getString(contentResolver, "device_name") }.getOrNull()
        val suffix = " (Trill TV)"
        var name = (configured ?: Build.MODEL).filterNot(Char::isISOControl).trim()
        while (name.toByteArray().size + suffix.length > 63) {
            name = name.dropLast(Character.charCount(name.codePointBefore(name.length)))
        }
        return (if (name.isBlank()) "Trill TV" else name + suffix).toByteArray()
    }

    private suspend fun readStatus(account: Account, id: String): JSONObject? = withContext(Dispatchers.IO) {
        runCatching { connection.rpc(account, id, "status", "-", 1, "tags:al") }.getOrNull()
    }

    private fun command(vararg command: Any) {
        scope.launch(Dispatchers.IO) {
            val account = connection.account ?: return@launch
            runCatching { connection.rpc(account, connection.playerId, *command) }
        }
    }

    private fun seekFromRemote(media: TvMediaKey, delta: Double) {
        scope.launch {
            val account = connection.account ?: return@launch
            val status = readStatus(account, connection.playerId) ?: return@launch
            val duration = status.optDouble("duration", 0.0)
            if (duration > 0) command("time", media.target(status.optDouble("time", 0.0), duration, delta))
        }
    }

    private fun showStatus(status: JSONObject) {
        volume.server(audio, status.optInt("mixer volume", Int.MIN_VALUE))?.let { command("mixer", "volume", it) }
        val track = status.optJSONArray("playlist_loop")?.optJSONObject(0)
        val title = track?.optString("title").orEmpty().ifBlank { "Trill" }
        val artist = track?.optString("artist").orEmpty()
        playing = status.optString("mode") == "play"
        if (playing && !focused) {
            focused = audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
            if (!focused) command("pause", 1)
        } else if (!playing && focused) {
            audio.abandonAudioFocusRequest(focus)
            focused = false
        }
        val state = when (status.optString("mode")) {
            "play" -> PlaybackState.STATE_PLAYING
            "pause" -> PlaybackState.STATE_PAUSED
            else -> PlaybackState.STATE_STOPPED
        }
        session.setMetadata(MediaMetadata.Builder().putString(MediaMetadata.METADATA_KEY_TITLE, title)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
            .putLong(MediaMetadata.METADATA_KEY_DURATION, (1_000 * status.optDouble("duration", 0.0)).toLong()).build())
        session.setPlaybackState(PlaybackState.Builder().setState(state,
            (1_000 * status.optDouble("time", 0.0)).toLong(), if (playing) 1f else 0f)
            .setActions(PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_STOP
                or PlaybackState.ACTION_SKIP_TO_NEXT or PlaybackState.ACTION_SKIP_TO_PREVIOUS or PlaybackState.ACTION_SEEK_TO
                or PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_FAST_FORWARD or PlaybackState.ACTION_REWIND).build())
        session.isActive = state != PlaybackState.STATE_STOPPED
        updateReceiver()
        val now = title to artist
        if (shownTitle != now) {
            shownTitle = now
            startForeground(NOTIFICATION, notification(title, artist))
        }
    }

    private fun openApp() = PendingIntent.getActivity(
        this, 0, Intent(this, TvActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun notification(title: String, summary: String): Notification =
        Notification.Builder(this, CHANNEL).setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle(title).setContentText(summary).setContentIntent(openApp()).setOnlyAlertOnce(true)
            .setStyle(Notification.MediaStyle().setMediaSession(session.sessionToken)).build()

    override fun onDestroy() {
        stopping = true
        library?.stop()
        audioDevice = 0
        scope.cancel()
        connectivity.bindProcessToNetwork(null)
        output.shutdown()
        if (focused) audio.abandonAudioFocusRequest(focus)
        runCatching { unregisterReceiver(volumeChanged) }
        if (activeService === this) activeService = null
        cast.stop()
        session.release()
        super.onDestroy()
    }

    companion object {
        private var activeService: TvPlaybackService? = null
        private var visible = false
        fun setVisible(value: Boolean) {
            visible = value
            activeService?.updateReceiver()
        }

        // Only set while the activity is in front of the media session.
        var playFocusedAlbum: (() -> Boolean)? = null
        const val STOP = "com.trillplayer.tv.STOP"
        private const val CHANNEL = "trill-tv-playback"
        private const val NOTIFICATION = 1
        private const val VOLUME_CHANGED = "android.media.VOLUME_CHANGED_ACTION"
        private const val EXTRA_STREAM = "android.media.EXTRA_VOLUME_STREAM_TYPE"
        @Volatile var audioDevice = 0
            private set
    }
}
