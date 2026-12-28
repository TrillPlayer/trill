@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package com.trillplayer.android

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.BatteryManager
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.SystemClock
import android.os.Looper
import android.os.PowerManager
import android.os.Message
import android.os.Messenger
import android.os.RemoteException
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.DeviceInfo
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.session.CommandButton
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionError
import androidx.media3.session.SessionResult
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.SettableFuture
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import kotlin.math.abs

class PlaybackService : MediaSessionService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private lateinit var api: TrillConnection
    private lateinit var local: ExoPlayer
    private lateinit var session: MediaSession
    private lateinit var home: TrillPlayer
    private lateinit var remote: TrillPlayer
    private var native: Messenger? = null
    private var binding = false
    private var requestedAddress: Pair<Network, String>? = null
    private var homeRefresh: Job? = null
    private var homeRouteRefresh: Job? = null
    private var homeAccount: Account? = null
    /** Downloads the home player may play instead of streaming (see [RustLibrary.localFiles]). */
    private var localFiles = ""
    private var localFilesJob: Job? = null
    private var remoteRefresh: Job? = null
    private var remoteId: String? = null
    private var playingDownload: Download? = null
    private var demo: DemoPlayback? = null
    private var positionJob: Job? = null
    private lateinit var audioManager: AudioManager
    private lateinit var power: PowerManager
    private var focusHeld = false
    private lateinit var focusRequest: AudioFocusRequest
    private var spokenControls = false
    private var batterySent: Pair<Int, Int>? = null
    private var batterySentAt = 0L
    /** The phone's player heard from Trill: its status may have changed. */
    private val homeChanged = Channel<Unit>(Channel.CONFLATED)
    /** The screen came on: catch up with what wasn't watched closely while it was off. */
    private val remoteWake = Channel<Unit>(Channel.CONFLATED)
    private val screenOn = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            homeChanged.trySend(Unit)
            remoteWake.trySend(Unit)
        }
    }

    private val homeRoutes = object : ConnectivityManager.NetworkCallback() {
        override fun onLost(network: Network) = refreshHomeRoute()
        override fun onAvailable(network: Network) = refreshHomeRoute()
    }

    private fun refreshHomeRoute() {
        scope.launch {
            val account = homeAccount ?: return@launch
            homeRouteRefresh?.cancel()
            homeRouteRefresh = scope.launch {
                val address = withContext(Dispatchers.IO) { runCatching { api.homeAddress(account.server) }.getOrNull() }
                if (homeAccount == account) updateHomeRoute(address)
            }
        }
    }

    private fun updateHomeRoute(address: Pair<Network, String>?) {
        if (!binding || requestedAddress == address) return
        requestedAddress = address
        runCatching {
            native?.send(Message.obtain(null, EngineService.ROUTE).apply {
                data = Bundle().apply { putParcelable("network", address?.first); putString("host", address?.second) }
            })
        }
    }

    private val engineConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            native = Messenger(binder)
            val (network, host) = requestedAddress ?: run { stopHome(); return }
            try {
                native?.send(Message.obtain(null, EngineService.START).apply {
                    data = Bundle().apply {
                        putString("host", host); putString("id", api.playerId); putParcelable("network", network)
                        putString("files", localFiles)
                    }
                    replyTo = Messenger(Handler(Looper.getMainLooper()) { reply ->
                        when (reply.what) {
                            EngineService.FAILED -> stopHome()
                            EngineService.CHANGED -> homeChanged.trySend(Unit)
                        }
                        true
                    })
                })
            } catch (_: RemoteException) {
                stopHome()
            }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            stopHome()
        }

        override fun onBindingDied(name: ComponentName) {
            stopHome()
        }
    }

    override fun onCreate() {
        super.onCreate()
        api = TrillConnection(this)
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(homeRoutes)
        power = getSystemService(PowerManager::class.java)
        registerReceiver(screenOn, IntentFilter(Intent.ACTION_SCREEN_ON))
        audioManager = getSystemService(AudioManager::class.java)
        focusRequest = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(android.media.AudioAttributes.Builder().setUsage(android.media.AudioAttributes.USAGE_MEDIA).build())
            .setOnAudioFocusChangeListener { change ->
                if (change == AudioManager.AUDIOFOCUS_LOSS || change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                    home.command("pause", 1)
                }
            }.build()
        local = ExoPlayer.Builder(this).setSeekBackIncrementMs(30_000).setSeekForwardIncrementMs(30_000).build().apply {
            setAudioAttributes(AudioAttributes.DEFAULT, true)
            setHandleAudioBecomingNoisy(true)
            setWakeMode(C.WAKE_MODE_LOCAL)
            addListener(object : Player.Listener {
                override fun onIsPlayingChanged(isPlaying: Boolean) {
                    if (!isPlaying) saveProgress()
                }
                override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
                    if (demo != null) updateSessionPlayer()
                }
                override fun onPositionDiscontinuity(oldPosition: Player.PositionInfo, newPosition: Player.PositionInfo, reason: Int) {
                    if (reason == Player.DISCONTINUITY_REASON_SEEK || reason == Player.DISCONTINUITY_REASON_AUTO_TRANSITION) saveProgress()
                }
            })
        }
        home = TrillPlayer(isRemote = false)
        remote = TrillPlayer(isRemote = true)
        val openPlayer = Intent(this, MainActivity::class.java).setAction(MainActivity.OPEN_NOW_PLAYING)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
        session = MediaSession.Builder(this, local).setCallback(SessionCallback())
            .setSessionActivity(PendingIntent.getActivity(this, 0, openPlayer, PendingIntent.FLAG_IMMUTABLE))
            .build()
        positionJob = scope.launch {
            while (true) {
                delay(4_000)
                if (local.isPlaying) { saveProgress(); demo?.remember() }
            }
        }
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo) = session

    private fun useSpokenControls(spoken: Boolean) {
        if (spoken == spokenControls) return
        spokenControls = spoken
        session.setMediaButtonPreferences(if (spoken) listOf(
            CommandButton.Builder(CommandButton.ICON_SKIP_BACK_30)
                .setDisplayName("Back 30 seconds").setPlayerCommand(Player.COMMAND_SEEK_BACK)
                .setSlots(CommandButton.SLOT_BACK).build(),
            CommandButton.Builder(CommandButton.ICON_SKIP_FORWARD_30)
                .setDisplayName("Forward 30 seconds").setPlayerCommand(Player.COMMAND_SEEK_FORWARD)
                .setSlots(CommandButton.SLOT_FORWARD).build(),
        ) else emptyList())
    }

    private inner class SessionCallback : MediaSession.Callback {
        override fun onConnect(session: MediaSession, controller: MediaSession.ControllerInfo): MediaSession.ConnectionResult {
            val commands = MediaSession.ConnectionResult.DEFAULT_SESSION_COMMANDS.buildUpon()
            if (controller.packageName == packageName) {
                for (action in listOf(PLAY_DOWNLOAD, START_HOME, STOP_HOME, SELECT_REMOTE)) commands.add(SessionCommand(action, Bundle.EMPTY))
            }
            return MediaSession.ConnectionResult.AcceptedResultBuilder(session).setAvailableSessionCommands(commands.build()).build()
        }

        override fun onCustomCommand(session: MediaSession, controller: MediaSession.ControllerInfo,
                                     command: SessionCommand, args: Bundle): ListenableFuture<SessionResult> {
            val result = SettableFuture.create<SessionResult>()
            scope.launch {
                try {
                    when (command.customAction) {
                        PLAY_DOWNLOAD -> playDownload(args.getString("id") ?: error("No download selected"))
                        START_HOME -> startHome()
                        STOP_HOME -> { stopHome(); stopLocal() }
                        SELECT_REMOTE -> selectRemote(args.getString("player"))
                        else -> error("Unknown playback command")
                    }
                    result.set(SessionResult(SessionResult.RESULT_SUCCESS))
                } catch (e: Exception) {
                    result.set(SessionResult(SessionError.ERROR_UNKNOWN,
                        Bundle().apply { putString("error", e.message ?: "Playback failed") }))
                }
            }
            return result
        }
    }

    private fun updateSessionPlayer() {
        val active = when {
            playingDownload != null -> local
            remoteId != null -> remote
            binding -> home
            else -> local
        }
        if (session.player !== active) session.player = active
        useSpokenControls(when (active) {
            home -> home.hasSpokenControls()
            remote -> remote.hasSpokenControls()
            else -> demo?.spoken == true || (playingDownload?.details()?.optLong("book_id") ?: 0L) > 0
        })
    }

    private fun selectRemote(player: String?) {
        val account = api.account
        val target = player?.takeIf { account != null && it != api.playerId }
        if (target == remoteId && (target == null || remoteRefresh?.isActive == true)) {
            remoteWake.trySend(Unit) // the page says something changed there
            return
        }
        remoteRefresh?.cancel()
        remoteRefresh = null
        remoteId = target
        remote.show(JSONObject())
        updateSessionPlayer()
        if (target == null || account == null) return

        remoteRefresh = scope.launch {
            while (api.account == account) {
                val available = remote.refresh(account, target)
                // The page says when something changes while it's open, and the position
                // is extrapolated. Nobody sees the lock screen while the screen is off.
                val playing = available && remote.isPlayingThere()
                remoteWake.waitFor(when {
                    power.isInteractive -> if (playing) 3_000 else 10_000
                    else -> if (playing) 15_000 else 60_000
                })
            }
            if (remoteId == target) selectRemote(null)
        }
    }

    private suspend fun startHome() {
        val account = api.account ?: error("Sign in to Trill")
        if (account.demo) {
            if (demo != null) return
            val server = withContext(Dispatchers.IO) { Demo.server(this@PlaybackService) }
            stopHome()
            stopLocal()
            demo = DemoPlayback(this, server, local)
            return
        }
        val address = withContext(Dispatchers.IO) { api.homeAddress(account.server) }
        if (binding && homeAccount == account) { updateHomeRoute(address); return }
        stopHome()
        stopLocal()
        requestedAddress = address
        homeAccount = account
        binding = bindService(Intent(this, EngineService::class.java), engineConnection, BIND_AUTO_CREATE)
        check(binding) { "Can’t start the home player" }
        updateSessionPlayer()
        localFilesJob = scope.launch {
            DownloadsDb.get(this@PlaybackService).downloads().observe(account.key).collect { downloads ->
                val files = withContext(Dispatchers.IO) { localFileList(downloads) }
                if (files == localFiles) return@collect
                localFiles = files
                runCatching {
                    native?.send(Message.obtain(null, EngineService.LOCAL_FILES).apply {
                        data = Bundle().apply { putString("files", files) }
                    })
                }
            }
        }
        homeRefresh = scope.launch {
            var lastDirectTry = 0L
            // Trill may still be acting on what the player just heard: look again soon after.
            var settle = false
            suspend fun rest(ms: Long) {
                if (homeChanged.waitFor(if (settle) minOf(ms, 1_000) else ms)) {
                    settle = true
                    delay(150)
                } else settle = false
            }
            while (api.account == account) {
                // On the relay at home (e.g. Trill restarted, or Wi-Fi was
                // slow to come up): go back to the direct route once it works.
                val now = SystemClock.elapsedRealtime()
                if (requestedAddress?.second == RemoteTunnel.host && now - lastDirectTry >= 10_000) {
                    lastDirectTry = now
                    val direct = withContext(Dispatchers.IO) {
                        if (api.onKnownHomeNetwork()) runCatching { api.homeAddress(account.server) }.getOrNull() else null
                    }
                    if (direct != null && direct.second != RemoteTunnel.host && homeAccount == account) updateHomeRoute(direct)
                }
                val index = home.queueIndex()
                if (requestedAddress == null) {
                    refreshHomeRoute()
                    rest(if (power.isInteractive) 750 else 5_000)
                    continue
                }
                val status = withContext(Dispatchers.IO) {
                    runCatching { playerStatus(account, api.playerId, index) }.getOrNull()
                }
                if (status == null || status.optInt("player_connected") == 0) {
                    rest(if (power.isInteractive) 750 else 5_000)
                    continue
                }
                reportBattery(account)
                if (status.optString("mode") == "play" && !focusHeld) {
                    focusHeld = audioManager.requestAudioFocus(focusRequest) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
                    if (!focusHeld) home.command("pause", 1)
                }
                if (status.optString("mode") != "play" && focusHeld) {
                    audioManager.abandonAudioFocusRequest(focusRequest)
                    focusHeld = false
                }
                home.show(status)
                // The player says when something changes, and its position is
                // extrapolated. This is for the rest: a radio station's next
                // song, or a change to the queue.
                rest(when {
                    power.isInteractive -> 5_000
                    status.optString("mode") == "play" -> 15_000
                    else -> 60_000
                })
            }
            if (homeAccount == account) stopHome()
        }
    }

    /** Tell Trill this device's battery level: on each change, and again every five minutes. */
    private suspend fun reportBattery(account: Account) {
        val battery = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) ?: return
        val level = battery.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = battery.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        if (!battery.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true) || level < 0 || scale <= 0) return
        val now = Pair(level * 100 / scale, if (battery.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0) 1 else 0)
        val time = SystemClock.elapsedRealtime()
        if (now == batterySent && time - batterySentAt < 300_000) return
        batterySent = now
        batterySentAt = time
        withContext(Dispatchers.IO) {
            runCatching { api.rpc(account, api.playerId, "battery", "percent:${now.first}", "charging:${now.second}") }
        }
    }

    private fun playerStatus(account: Account, player: String, index: Int): JSONObject {
        val status = api.rpc(account, player, "status", (index - 1).coerceAtLeast(0), 3, "tags:ald")
        if (status.has("error")) throw java.io.IOException(status.getString("error"))
        return if (status.optInt("playlist_tracks") > 0 && status.currentTrack() == null) {
            val current = (status.optInt("playlist_cur_index") - 1).coerceAtLeast(0)
            api.rpc(account, player, "status", current, 3, "tags:ald")
        } else status
    }

    /** Ready downloads as the player takes them: revision, MIME type and path. */
    private fun localFileList(downloads: List<Download>) = buildString {
        for (download in downloads.filter { it.ready }) {
            for (track in download.tracks()) {
                val file = download.file(this@PlaybackService, track)
                val revision = track.optString("revision")
                if (revision.isEmpty() || !file.isFile) continue
                append(revision).append('\t').append(track.optString("mime")).append('\t').append(file.absolutePath).append('\n')
            }
        }
    }

    private fun stopHome() {
        demo?.release()
        demo = null
        homeRefresh?.cancel()
        homeRefresh = null
        localFilesJob?.cancel()
        localFilesJob = null
        localFiles = ""
        homeRouteRefresh?.cancel()
        homeRouteRefresh = null
        homeAccount = null
        batterySent = null
        if (focusHeld) audioManager.abandonAudioFocusRequest(focusRequest)
        focusHeld = false
        runCatching { native?.send(Message.obtain(null, EngineService.STOP)) }
        if (binding) unbindService(engineConnection)
        binding = false
        native = null
        requestedAddress = null
        home.show(JSONObject())
        updateSessionPlayer()
    }

    private suspend fun playDownload(id: String) {
        val account = api.account ?: error("Choose a listener first")
        val dao = DownloadsDb.get(this).downloads()
        val item = dao.get(account.key, id)?.takeIf { it.ready } ?: error("Download is still preparing")
        val details = item.details()
        val tracks = item.tracks()
        require(tracks.isNotEmpty() && tracks.all { item.file(this, it).isFile }) { "Some media files are missing" }
        val book = details.optLong("book_id")
        val saved = if (book > 0) dao.position(item.owner, book) else null
        var offset = saved?.position ?: details.optLong("position_ms")
        var index = 0
        while (index < tracks.lastIndex && offset >= tracks[index].optLong("duration_ms")) {
            offset -= tracks[index].optLong("duration_ms")
            index++
        }
        offset = offset.coerceIn(0, tracks[index].optLong("duration_ms"))
        stopHome()
        stopLocal()
        playingDownload = item
        offlineDownloadId = item.id
        val artworkUri = item.artwork(this).takeIf { it.isFile }?.let(Uri::fromFile)
        updateSessionPlayer()
        local.setMediaItems(tracks.map { track ->
            MediaItem.Builder().setMediaId(track.getLong("id").toString()).setUri(Uri.fromFile(item.file(this, track)))
                .setMimeType(track.getString("mime"))
                .setMediaMetadata(MediaMetadata.Builder().setTitle(track.getString("title"))
                    .setArtist(item.artist).setAlbumTitle(item.title).setArtworkUri(artworkUri)
                    .setDurationMs(track.optLong("duration_ms").takeIf { it > 0 })
                    .setMediaType(if (book > 0) MediaMetadata.MEDIA_TYPE_AUDIO_BOOK_CHAPTER else MediaMetadata.MEDIA_TYPE_MUSIC)
                    .build()).build()
        }, index, offset)
        local.prepare()
        local.play()
    }

    private fun stopLocal() {
        saveProgress()
        playingDownload = null
        offlineDownloadId = null
        local.stop()
        local.clearMediaItems()
        updateSessionPlayer()
    }

    private fun saveProgress() {
        val item = playingDownload ?: return
        val details = item.details()
        val book = details.optLong("book_id").takeIf { it > 0 } ?: return
        val index = local.currentMediaItemIndex
        val tracks = item.tracks()
        val track = tracks.getOrNull(index) ?: return
        val offset = local.currentPosition.coerceIn(0, track.optLong("duration_ms"))
        val position = tracks.take(index).sumOf { it.optLong("duration_ms") } + offset
        scope.launch {
            val dao = DownloadsDb.get(this@PlaybackService).downloads()
            val previous = dao.position(item.owner, book)
            if (previous?.position == position) return@launch
            dao.save(ListeningPosition(item.owner, book, track.getLong("id"), offset, position,
                previous?.basePosition ?: details.optLong("position_ms"),
                if (previous != null) previous.baseUpdated else if (details.isNull("updated")) null else details.getLong("updated"),
                pending = true, conflict = previous?.conflict == true))
        }
    }

    private inner class TrillPlayer(private val isRemote: Boolean) : SimpleBasePlayer(Looper.getMainLooper()) {
        private var status = JSONObject()
        private val requests = Mutex()
        private var artworkPath: String? = null
        private var artwork: ByteArray? = null
        private var artworkJob: Job? = null

        fun queueIndex() = status.optInt("playlist_cur_index")
        fun isPlayingThere() = status.optString("mode") == "play"

        private fun target() = if (isRemote) remoteId else api.playerId

        suspend fun refresh(account: Account, player: String): Boolean = requests.withLock {
            val index = queueIndex()
            val updated = withContext(Dispatchers.IO) {
                runCatching { playerStatus(account, player, index) }.getOrElse { JSONObject() }
            }
            val connected = updated.optInt("player_connected") == 1
            if (target() == player && api.account == account) show(if (connected) updated else JSONObject())
            connected
        }

        fun show(value: JSONObject) {
            status = value
            val track = status.currentTrack()
            val remote = status.optJSONObject("remoteMeta")
            val path = track?.text("artwork_url") ?: remote?.text("artwork_url")
                ?: track?.optLong("id", -1)?.takeIf { it >= 0 }?.let { "/music/$it/cover_440x440_m.jpg" }
            if (path != artworkPath) {
                artworkJob?.cancel()
                artwork = null
                artworkPath = path
                val account = api.account
                if (path != null && account != null) artworkJob = scope.launch {
                    artwork = withContext(Dispatchers.IO) {
                        try { api.playbackArtwork(account, path) } catch (_: java.io.IOException) { null }
                    }
                    invalidateState()
                }
            }
            if (session.player === this) useSpokenControls(hasSpokenControls())
            invalidateState()
        }

        private fun isSpoken(track: JSONObject?) =
            status.has("audiobook") || track?.optString("url")?.startsWith("podcast:ep:") == true

        fun hasSpokenControls() = isSpoken(status.currentTrack()) && status.optInt("can_seek") == 1

        fun command(vararg cmd: Any, preservePause: Boolean = false): ListenableFuture<*> {
            val account = api.account ?: return Futures.immediateFailedFuture<Any>(AwayFromHome())
            val player = target() ?: return Futures.immediateFailedFuture<Any>(AwayFromHome())
            val result = SettableFuture.create<Unit>()
            scope.launch {
                try {
                    requests.withLock {
                        check(target() == player && api.account == account) { "The selected player changed" }
                        val index = queueIndex()
                        val paused = preservePause && status.optString("mode") == "pause"
                        val updated = withContext(Dispatchers.IO) {
                            api.rpc(account, player, *cmd)
                            if (paused) api.rpc(account, player, "pause", 1)
                            playerStatus(account, player, index)
                        }
                        if (target() == player && api.account == account) show(updated)
                    }
                    result.set(Unit)
                } catch (e: Exception) {
                    result.setException(e)
                }
            }
            return result
        }

        override fun getState(): State {
            val queue = status.optJSONArray("playlist_loop").objects()
            val current = queue.indexOfFirst { it.optInt("playlist index", -1) == queueIndex() }
            val track = queue.getOrNull(current)
            val mode = status.optString("mode")
            val seekable = status.optInt("can_seek") == 1
            val spoken = isSpoken(track)
            val adjustable = isRemote && status.optInt("player_connected") == 1 &&
                status.optInt("digital_volume_control") == 1 && !status.optBoolean("local_volume")
            val duration = (status.optDouble("duration", 0.0) * 1000).toLong()
            val commands = Player.Commands.Builder().add(Player.COMMAND_GET_CURRENT_MEDIA_ITEM)
                .add(Player.COMMAND_GET_METADATA).add(Player.COMMAND_GET_TIMELINE)
            if (adjustable) commands.add(Player.COMMAND_GET_DEVICE_VOLUME)
                .add(Player.COMMAND_SET_DEVICE_VOLUME_WITH_FLAGS).add(Player.COMMAND_ADJUST_DEVICE_VOLUME_WITH_FLAGS)
            if (track != null) {
                commands.add(Player.COMMAND_PLAY_PAUSE).add(Player.COMMAND_STOP)
                if (current > 0 || seekable) commands.add(Player.COMMAND_SEEK_TO_PREVIOUS)
                if (current > 0) commands.add(Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM)
                if (current + 1 < queue.size) commands.add(Player.COMMAND_SEEK_TO_NEXT).add(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)
                if (seekable) commands.add(Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM)
                if (seekable && spoken) commands.add(Player.COMMAND_SEEK_BACK).add(Player.COMMAND_SEEK_FORWARD)
            }
            val state = State.Builder().setAvailableCommands(commands.build())
                .setPlaybackState(if (track == null) Player.STATE_IDLE else Player.STATE_READY)
                .setPlayWhenReady(mode == "play", Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
                .setSeekBackIncrementMs(30_000).setSeekForwardIncrementMs(30_000)
            if (adjustable) {
                val volume = status.optInt("mixer volume").coerceIn(-100, 100)
                state.setDeviceInfo(REMOTE_VOLUME).setDeviceVolume(abs(volume)).setIsDeviceMuted(volume < 0)
            }
            if (track != null) {
                val book = status.optJSONObject("audiobook")
                val radio = status.optJSONObject("remoteMeta")?.takeUnless { spoken }
                val metadata = MediaMetadata.Builder()
                    .setTitle(radio?.text("title") ?: track.text("title") ?: status.text("current_title"))
                    .setArtist(book?.text("author") ?: radio?.text("artist") ?: track.text("artist"))
                    .setAlbumTitle(book?.text("title") ?: radio?.text("album") ?: track.text("album"))
                    .setDurationMs(duration.takeIf { it > 0 })
                    .setMediaType(when {
                        book != null -> MediaMetadata.MEDIA_TYPE_AUDIO_BOOK_CHAPTER
                        spoken -> MediaMetadata.MEDIA_TYPE_PODCAST_EPISODE
                        radio != null -> MediaMetadata.MEDIA_TYPE_RADIO_STATION
                        else -> MediaMetadata.MEDIA_TYPE_MUSIC
                    })
                artwork?.let { metadata.setArtworkData(it, MediaMetadata.PICTURE_TYPE_FRONT_COVER) }
                val item = MediaItem.Builder().setMediaId(track.optString("id", "home"))
                    .setMediaMetadata(metadata.build()).build()
                val position = (status.optDouble("time", 0.0) * 1000).toLong().coerceAtLeast(0)
                state.setPlaylist(queue.mapIndexed { i, entry ->
                    val playable = if (i == current) item else MediaItem.Builder().setMediaId(entry.optString("id"))
                        .setMediaMetadata(MediaMetadata.Builder().setTitle(entry.text("title")).setArtist(entry.text("artist")).build())
                        .build()
                    val entryDuration = if (i == current) duration else (entry.optDouble("duration", 0.0) * 1000).toLong()
                    MediaItemData.Builder("${entry.optInt("playlist index")}:${playable.mediaId}")
                        .setMediaItem(playable).setIsSeekable(if (i == current) seekable else entryDuration > 0)
                        .setIsDynamic(entryDuration <= 0)
                        .setDurationUs(if (entryDuration > 0) entryDuration * 1000 else C.TIME_UNSET).build()
                }).setCurrentMediaItemIndex(current)
                val shown = if (duration > 0) position.coerceAtMost(duration) else position
                // Status comes every few seconds at most: carry the position on between them.
                if (mode == "play") state.setContentPositionMs(PositionSupplier.getExtrapolating(shown, 1f))
                else state.setContentPositionMs(shown)
            }
            return state.build()
        }

        override fun handleSetPlayWhenReady(playWhenReady: Boolean) = command("pause", if (playWhenReady) 0 else 1)
        override fun handleStop() = command("stop")
        override fun handleIncreaseDeviceVolume(flags: Int) = command("mixer", "volume", "+5")
        override fun handleDecreaseDeviceVolume(flags: Int) = command("mixer", "volume", "-5")
        override fun handleSetDeviceVolume(deviceVolume: Int, flags: Int) = command("mixer", "volume", deviceVolume)
        override fun handleSetDeviceMuted(muted: Boolean, flags: Int) = command("mixer", "muting", if (muted) 1 else 0)
        override fun handleSeek(mediaItemIndex: Int, positionMs: Long, seekCommand: Int): ListenableFuture<*> =
            when (seekCommand) {
                Player.COMMAND_SEEK_TO_NEXT, Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
                Player.COMMAND_SEEK_TO_PREVIOUS, Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM -> {
                    val index = status.optJSONArray("playlist_loop")?.optJSONObject(mediaItemIndex)
                        ?.optInt("playlist index", queueIndex()) ?: queueIndex()
                    // A skip starts a paused or stopped player, as it does in the app.
                    if (index == queueIndex()) command("time", 0) else command("playlist", "index", index)
                }
                Player.COMMAND_SEEK_BACK, Player.COMMAND_SEEK_FORWARD ->
                    if (status.has("audiobook")) command("bookseek", if (seekCommand == Player.COMMAND_SEEK_BACK) "-30000" else "+30000", preservePause = true)
                    else command("time", positionMs / 1000.0, preservePause = true)
                else -> command("time", positionMs / 1000.0, preservePause = true)
            }
    }

    override fun onDestroy() {
        getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(homeRoutes)
        unregisterReceiver(screenOn)
        selectRemote(null)
        stopHome()
        stopLocal()
        positionJob?.cancel()
        session.release()
        local.release()
        scope.cancel()
        super.onDestroy()
    }

    companion object {
        const val PLAY_DOWNLOAD = "trill.playDownload"
        const val START_HOME = "trill.startHome"
        const val STOP_HOME = "trill.stopHome"
        const val SELECT_REMOTE = "trill.selectRemote"
        private val REMOTE_VOLUME = DeviceInfo.Builder(DeviceInfo.PLAYBACK_TYPE_REMOTE).setMaxVolume(100).build()
        @Volatile var offlineDownloadId: String? = null
            private set
    }
}

/** Wait for a signal, at most [ms]. True if one came. */
private suspend fun Channel<Unit>.waitFor(ms: Long): Boolean = withTimeoutOrNull(ms) { receive() } != null

private fun JSONObject.text(key: String): String? =
    if (isNull(key)) null else optString(key).takeIf { it.isNotBlank() }

private fun JSONObject.currentTrack(): JSONObject? {
    val index = optInt("playlist_cur_index", -1)
    return optJSONArray("playlist_loop").objects().firstOrNull { it.optInt("playlist index", -2) == index }
}
