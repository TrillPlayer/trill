package com.trillplayer.android

import android.Manifest
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.LayerDrawable
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.Bundle
import android.util.Base64
import android.view.Gravity
import android.view.KeyEvent
import android.view.ViewGroup
import android.webkit.PermissionRequest
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.C
import androidx.media3.common.DeviceInfo
import androidx.lifecycle.lifecycleScope
import androidx.media3.common.Player
import androidx.media3.session.MediaController
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionResult
import androidx.media3.session.SessionToken
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import androidx.core.content.FileProvider
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

class MainActivity : ComponentActivity() {
    private lateinit var web: WebView
    private lateinit var webFrame: FrameLayout
    private var gridFullscreen = false
    private var gridCutout: Insets? = null
    private lateinit var api: TrillConnection
    private lateinit var downloads: Downloads
    private val audioShare = AudioShareLauncher(this)
    private val controllerConnection = lazy {
        MediaController.Builder(this, SessionToken(this, ComponentName(this, PlaybackService::class.java))).buildAsync()
    }
    private val controller by controllerConnection
    private var fileCallback: ValueCallback<Array<Uri>>? = null
    private val chooseFile = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        fileCallback?.onReceiveValue(WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data))
        fileCallback = null
    }
    private var microphone: PermissionRequest? = null
    private val askMicrophone = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        microphone?.let { if (granted) it.grant(MICROPHONE) else it.deny() }
        microphone = null
    }
    @Volatile private var online = false
    private var refreshedAccount: Account? = null
    private var routedVolumeKey: Int? = null
    private val networkChanges = object : ConnectivityManager.NetworkCallback() {
        override fun onLost(network: Network) {
            online = false
            refreshConnection()
        }

        override fun onAvailable(network: Network) = refreshConnection()

        private fun refreshConnection() = runOnUiThread {
            if (!isDestroyed) web.evaluateJavascript("window.TrillAndroid?.reconnect()", null)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val webView = WebViewCompat.getCurrentWebViewPackage(this)?.versionName?.substringBefore('.')?.toIntOrNull()
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) || webView != null && webView < OLDEST_WEBVIEW) {
            setContentView(TextView(this).apply {
                text = "Update Android System WebView to open Trill."
                gravity = Gravity.CENTER
            })
            return
        }

        api = TrillConnection(applicationContext)
        downloads = Downloads(applicationContext)
        volumeControlStream = AudioManager.STREAM_MUSIC
        web = WebView(this)
        val dark = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        web.setBackgroundColor(Color.parseColor(if (dark) "#151817" else "#E3E6E4"))
        webFrame = FrameLayout(this).apply {
            background = barColours(if (dark) "#232826" else "#FFFFFF", if (dark) "#1C201E" else "#F3F5F4")
            addView(web, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        }
        setContentView(webFrame)
        ViewCompat.setOnApplyWindowInsetsListener(webFrame) { view, insets ->
            val padding = if (gridFullscreen) {
                val cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
                if (gridCutout != cutout) {
                    gridCutout = cutout
                    val density = resources.displayMetrics.density
                    web.evaluateJavascript(
                        "window.TrillAndroid?.setGridInsets(${cutout.top / density}, ${cutout.right / density}, ${cutout.bottom / density})",
                        null,
                    )
                }
                Insets.NONE
            } else insets.getInsets(WindowInsetsCompat.Type.systemBars() or
                WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
            view.setPadding(padding.left, padding.top, padding.right, padding.bottom)
            WindowInsetsCompat.CONSUMED
        }
        configureWebView()
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                web.evaluateJavascript("window.TrillAndroid?.back() === true") { handled ->
                    if (handled != "true") finish()
                }
            }
        })
        web.loadUrl("$ORIGIN/" + if (intent.action == OPEN_NOW_PLAYING) "#/now" else "")
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(networkChanges)
    }

    override fun onStart() {
        super.onStart()
        if (::web.isInitialized) web.resumeTimers()
    }

    // Behind another app or a dark screen, the page has nothing to keep up to date.
    override fun onStop() {
        if (::web.isInitialized) web.pauseTimers()
        super.onStop()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (::web.isInitialized) web.invalidate()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode in VOLUME_KEYS && controllerConnection.isInitialized() && controller.isDone) {
            val active = runCatching { controller.get() }.getOrNull()
            if (active?.isConnected == true && active.deviceInfo.playbackType == DeviceInfo.PLAYBACK_TYPE_REMOTE &&
                active.isCommandAvailable(Player.COMMAND_ADJUST_DEVICE_VOLUME_WITH_FLAGS)) {
                routedVolumeKey = keyCode
                val step = when (keyCode) {
                    KeyEvent.KEYCODE_VOLUME_UP -> 1
                    KeyEvent.KEYCODE_VOLUME_DOWN -> -1
                    else -> 0
                }
                if (step != 0) {
                    // Android shows no volume panel for a key the app takes, so the web
                    // UI steps the player and shows its own; if it can't, step it here.
                    web.evaluateJavascript("window.TrillAndroid?.volumeKey($step) === true") { shown ->
                        if (shown != "true" && active.isConnected) {
                            if (step > 0) active.increaseDeviceVolume(C.VOLUME_FLAG_SHOW_UI)
                            else active.decreaseDeviceVolume(C.VOLUME_FLAG_SHOW_UI)
                        }
                    }
                } else if (event.repeatCount == 0) {
                    active.setDeviceMuted(!active.isDeviceMuted, C.VOLUME_FLAG_SHOW_UI)
                }
                return true
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (routedVolumeKey == keyCode) {
            routedVolumeKey = null
            web.evaluateJavascript("window.TrillAndroid?.volumeKeyUp()", null)
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (::web.isInitialized && intent.action == OPEN_NOW_PLAYING) {
            web.evaluateJavascript("location.hash = '#/now'", null)
        }
    }

    // Behind the system's bars: the colour of Trill's header above, and of its tabs below.
    private fun barColours(top: String, bottom: String) = LayerDrawable(arrayOf(
        ColorDrawable(Color.parseColor(top)),
        ColorDrawable(Color.parseColor(bottom)),
    )).apply {
        setLayerGravity(1, Gravity.BOTTOM)
        setLayerHeight(1, (96 * resources.displayMetrics.density).toInt())
    }

    // Bedtime mode, and Now Playing on its side, are dark to the edges whatever
    // the phone's own theme. An empty colour puts the usual ones back.
    private fun setDarkBars(colour: String) {
        val enabled = colour.isNotEmpty()
        val dark = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        webFrame.background = if (enabled) barColours(colour, colour)
            else barColours(if (dark) "#232826" else "#FFFFFF", if (dark) "#1C201E" else "#F3F5F4")
        WindowCompat.getInsetsController(window, webFrame).run {
            isAppearanceLightStatusBars = !enabled && !dark
            isAppearanceLightNavigationBars = !enabled && !dark
        }
    }

    private fun setGridFullscreen(enabled: Boolean) {
        if (gridFullscreen == enabled) return
        gridFullscreen = enabled
        gridCutout = null
        val controller = WindowCompat.getInsetsController(window, webFrame)
        val bars = WindowInsetsCompat.Type.systemBars()
        if (enabled) {
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(bars)
        } else {
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_DEFAULT
            controller.show(bars)
        }
        ViewCompat.requestApplyInsets(webFrame)
    }

    @android.annotation.SuppressLint("SetJavaScriptEnabled")
    private fun configureWebView() {
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }
        web.webChromeClient = object : WebChromeClient() {
            // Spoken announcements. Nothing but Trill's own page, and only the microphone.
            override fun onPermissionRequest(request: PermissionRequest) {
                if (!local(request.origin) || !request.resources.contentEquals(MICROPHONE)) {
                    request.deny()
                } else if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                    request.grant(MICROPHONE)
                } else {
                    microphone?.deny()
                    microphone = request
                    askMicrophone.launch(Manifest.permission.RECORD_AUDIO)
                }
            }

            override fun onPermissionRequestCanceled(request: PermissionRequest) {
                if (microphone == request) microphone = null
            }

            override fun onShowFileChooser(
                view: WebView, callback: ValueCallback<Array<Uri>>, params: FileChooserParams
            ): Boolean {
                if (!online) return false
                fileCallback?.onReceiveValue(null)
                fileCallback = callback
                chooseFile.launch(Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "image/*"
                })
                return true
            }
        }
        web.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                if (local(request.url)) return request.url.path != "/"
                if (request.isForMainFrame && request.url.scheme in listOf("http", "https")) {
                    runCatching { startActivity(Intent(Intent.ACTION_VIEW, request.url)) }
                }
                return true
            }

            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                if (!local(request.url)) {
                    val image = request.requestHeaders.entries.any {
                        it.key.equals("Accept", true) && it.value.startsWith("image/")
                    }
                    return if (online && image && request.url.scheme == "https") null else unavailable()
                }
                return intercept(request.url)
            }
        }
        WebViewCompat.addWebMessageListener(web, "TrillNative", setOf(ORIGIN)) { _, message, _, mainFrame, reply ->
            if (!mainFrame) return@addWebMessageListener
            val data = runCatching { JSONObject(message.data ?: "") }.getOrNull() ?: return@addWebMessageListener
            lifecycleScope.launch {
                val result = JSONObject().put("id", data.optInt("id"))
                try {
                    result.put("value", handle(data))
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    result.put("error", e.message ?: "Trill request failed")
                }
                reply.postMessage(result.toString())
            }
        }
    }

    private fun intercept(uri: Uri): WebResourceResponse {
        val path = uri.path ?: return unavailable()
        if (path == "/" || path.startsWith("/ui/")) {
            val asset = if (path == "/") "index.html" else path.removePrefix("/")
            val mime = when (asset.substringAfterLast('.')) {
                "html" -> "text/html"
                "js" -> "text/javascript"
                "css" -> "text/css"
                "ttf" -> "font/ttf"
                "png" -> "image/png"
                "svg" -> "image/svg+xml"
                else -> return unavailable()
            }
            return try {
                WebResourceResponse(mime, "UTF-8", 200, "OK", mapOf(
                    "Content-Security-Policy" to "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
                        "img-src 'self' data: blob: https:; font-src 'self'; connect-src 'self'; frame-src 'none'; base-uri 'none'",
                    "X-Content-Type-Options" to "nosniff"
                ), assets.open(asset))
            } catch (_: IOException) {
                unavailable()
            }
        }
        if (path == "/download-cover") {
            val owner = api.account?.key ?: return unavailable()
            val id = uri.getQueryParameter("id") ?: return unavailable()
            val file = runBlocking { downloads.dao.get(owner, id) }?.artwork(this)
            return try {
                if (file?.isFile == true) WebResourceResponse("image/jpeg", null, 200, "OK",
                    mapOf("Cache-Control" to "no-store"), file.inputStream()) else placeholder()
            } catch (_: IOException) { placeholder() }
        }
        if (path == "/imageproxy/none" && (!online || api.account?.demo == true)) return placeholder()
        if (!online || !(path == "/events" || path.startsWith("/music/") ||
                path.startsWith("/imageproxy/") || path.startsWith("/icons/"))) return unavailable()
        val server = api.address ?: return unavailable()
        return try {
            val response = api.webRequest(server, uri.encodedPath + (uri.encodedQuery?.let { "?$it" } ?: ""))
            val body = response.body
            if (!response.isSuccessful || body == null) {
                response.close()
                unavailable()
            } else {
                val type = body.contentType()
                val mime = type?.let { "${it.type}/${it.subtype}" } ?: "application/octet-stream"
                if (mime.startsWith("image/") || path == "/events" && mime == "text/event-stream") {
                    WebResourceResponse(mime, if (path == "/events") "UTF-8" else null, body.byteStream())
                } else {
                    response.close()
                    unavailable()
                }
            }
        } catch (_: IOException) {
            unavailable()
        }
    }

    private fun placeholder(): WebResourceResponse {
        val dark = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        val theme = if (dark) "dark" else "light"
        return WebResourceResponse("image/png", null, assets.open("ui/trill-bird-$theme.png"))
    }

    private suspend fun handle(data: JSONObject): Any = when (data.getString("action")) {
        "context" -> contextState()
        "discover" -> withContext(Dispatchers.IO) { api.discoverServers() }
        "connect" -> {
            val address = api.verifyServer(data.getString("address"))
            withContext(Dispatchers.IO) { api.people(address) }
            if (api.account?.server?.let { it != address } == true) signOut()
            api.rememberAddress(address)
            contextState(connected = true)
        }
        "startDemo" -> {
            withContext(Dispatchers.IO) { Demo.install(applicationContext) }
            signOut()
            api.useDemo()
            contextState(connected = true)
        }
        "demoProgress" -> Demo.progress ?: JSONObject.NULL
        "leaveDemo" -> {
            api.account?.takeIf { it.demo }?.let { account ->
                signOut()
                api.rememberAddress(null)
                withContext(Dispatchers.IO) {
                    downloads.forget(account.key)
                    Demo.remove(applicationContext)
                }
            }
            contextState()
        }
        "request" -> request(data)
        "darkBars" -> { setDarkBars(data.getString("colour")); true }
        "gridFullscreen" -> { setGridFullscreen(data.getBoolean("enabled")); true }
        "shareFile" -> shareFile(data)
        "shareAudio" -> { audioShare.choose(api, requireAccount()); true }
        "stopSharing" -> { audioShare.stop(); true }
        "startPhone" -> send(PlaybackService.START_HOME)
        "selectMediaPlayer" -> send(PlaybackService.SELECT_REMOTE, Bundle().apply {
            if (!data.isNull("player")) putString("player", data.getString("player"))
        })
        "download" -> {
            val account = requireAccount()
            val kind = data.getString("kind")
            require(kind == "album" || kind == "track")
            withContext(Dispatchers.IO) {
                val manifest = api.manifest(account, kind, data.getLong("itemId"))
                    ?: throw IOException("No media is available for download")
                downloads.queue(account.key, manifest, pinned = true)
            }
            true
        }
        "downloads" -> downloadState()
        "downloadAuto" -> {
            downloads.setAuto(requireAccount(), data.getBoolean("enabled"))
            true
        }
        "removeDownload" -> {
            val account = requireAccount()
            val item = downloads.dao.get(account.key, data.getString("itemId"))
            if (item != null) {
                if (PlaybackService.offlineDownloadId == item.id) send(PlaybackService.STOP_HOME)
                withContext(Dispatchers.IO) { downloads.remove(item) }
            }
            true
        }
        "resolveDownload" -> {
            val account = requireAccount()
            downloads.dao.resolve(account.key, data.getLong("book"), data.getBoolean("keepPhone"))
            downloads.refresh(account)
            true
        }
        "playDownload" -> send(PlaybackService.PLAY_DOWNLOAD, Bundle().apply {
            putString("id", data.getString("itemId"))
        })
        "localPlayback" -> localPlayback()
        "localControl" -> {
            val player = player()
            check(PlaybackService.offlineDownloadId != null) { "Choose a downloaded item" }
            when (data.getString("control")) {
                "toggle" -> if (player.playWhenReady) player.pause() else player.play()
                "previous" -> { player.seekToPreviousMediaItem(); player.play() }
                "next" -> { player.seekToNextMediaItem(); player.play() }
                "seek" -> player.seekTo(data.getLong("position").coerceAtLeast(0))
                "stop" -> send(PlaybackService.STOP_HOME)
                else -> error("Unknown playback control")
            }
            true
        }
        else -> error("Unknown Android action")
    }

    private suspend fun signOut() {
        audioShare.stop()
        send(PlaybackService.SELECT_REMOTE)
        send(PlaybackService.STOP_HOME)
        withContext(Dispatchers.IO) { api.logout() }
        refreshedAccount = null
    }

    private suspend fun contextState(connected: Boolean = false): JSONObject {
        if (api.account?.demo == true && !Demo.installed(this)) {
            api.logout()
            api.rememberAddress(null)
        }
        val server = api.address
        online = connected || server != null && withContext(Dispatchers.IO) {
            try {
                api.people(server)
                true
            } catch (_: IOException) { false }
        }
        val account = api.account
        if (online && account != null && refreshedAccount != account) {
            downloads.refresh(account)
            refreshedAccount = account
        }
        if (online && account != null) withContext(Dispatchers.IO) { runCatching { api.ensureRemote(account) } }
        if (!online) refreshedAccount = null
        val demo = online && account?.demo == true
        // The demo has only this player, so it's always ready to use.
        if (demo && PlaybackService.offlineDownloadId == null) send(PlaybackService.START_HOME)
        return JSONObject().put("online", online).put("address", server ?: JSONObject.NULL)
            .put("canShareAudio", android.os.Build.VERSION.SDK_INT >= 29 && account?.guest == false && !demo)
            .put("demo", demo)
            .put("sharingAudio", AudioShareService.room ?: JSONObject.NULL)
            .put("phoneId", api.playerId).put("signedIn", account != null)
            .put("phoneName", phonePlayerName(this))
    }

    // A tour is one file: fetch it into the cache and offer Android's share sheet.
    private suspend fun shareFile(data: JSONObject): Boolean {
        val server = api.address ?: throw AwayFromHome()
        if (!online) throw AwayFromHome()
        val path = route(data.getString("path"))
        require(path.startsWith("/api/tours/") && path.endsWith("/download")) { "Only tours can be shared" }
        val name = data.getString("name").replace(Regex("[^A-Za-z0-9._-]"), "_").take(80)
        val file = withContext(Dispatchers.IO) {
            val dir = File(cacheDir, "shared").apply { mkdirs(); listFiles()?.forEach { it.delete() } }
            api.webRequest(server, path).use { response ->
                if (!response.isSuccessful) throw IOException("Couldn't fetch the tour")
                val body = response.body ?: throw IOException("Couldn't fetch the tour")
                File(dir, name).also { out -> body.byteStream().use { input -> out.outputStream().use { input.copyTo(it) } } }
            }
        }
        val uri = FileProvider.getUriForFile(this, "$packageName.files", file)
        val title = data.optString("title").ifEmpty { "Trill tour" }
        val send = Intent(Intent.ACTION_SEND).setType("application/json")
            .putExtra(Intent.EXTRA_STREAM, uri).putExtra(Intent.EXTRA_SUBJECT, title)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        startActivity(Intent.createChooser(send, "Share $title"))
        return true
    }

    private suspend fun request(data: JSONObject): JSONObject {
        val server = api.address ?: throw AwayFromHome()
        if (!online) throw AwayFromHome()
        val path = route(data.getString("path"))
        val method = data.optString("method", "GET")
        require(method in setOf("GET", "POST", "PUT", "DELETE")) { "Unsupported Trill request" }
        val body = data.optString("body")
        if (path == "/api/logout" && method == "POST") {
            signOut()
            return result(200, """{"ok":true}""")
        }
        return withContext(Dispatchers.IO) {
            if (path == "/api/login" && method == "POST") {
                val input = JSONObject(body)
                val person = api.login(server, input.getLong("user_id"), input.optString("pin"))
                runCatching { api.ensureRemote(person, freshLogin = true) }
                downloads.refresh(person)
                api.webRequest(server, "/api/people").use { result(it.code, it.body?.string().orEmpty()) }
            } else {
                val type = data.optString("contentType", "application/json").toMediaTypeOrNull()
                val encoded = data.optString("binary")
                require(encoded.length <= 14_000_000) { "Image is too large" }
                val requestBody = when {
                    encoded.isNotEmpty() -> Base64.decode(encoded, Base64.DEFAULT).toRequestBody(type)
                    method == "POST" || method == "PUT" || body.isNotEmpty() -> body.toRequestBody(type)
                    else -> null
                }
                api.webRequest(server, path, method, requestBody).use {
                    result(it.code, it.body?.string().orEmpty())
                }
            }
        }
    }

    private suspend fun downloadState(): JSONObject {
        val account = api.account
        val items = account?.let { downloads.dao.observe(it.key).first() }.orEmpty()
        val conflicts = account?.let { downloads.dao.conflicts(it.key).first() }.orEmpty()
        return JSONObject().put("auto", account?.let { downloads.autoEnabled(it.key) } ?: false)
            .put("items", JSONArray(items.map { item ->
                JSONObject().put("id", item.id).put("title", item.title).put("artist", item.artist)
                    .put("ready", item.ready).put("error", item.error).put("bytes", item.bytes())
                    .put("book", item.details().optLong("book_id")).put("tracks", item.tracks().size)
            })).put("conflicts", JSONArray(conflicts.map { it.book }))
    }

    private suspend fun localPlayback(): Any {
        val id = PlaybackService.offlineDownloadId ?: return JSONObject.NULL
        val player = player()
        return JSONObject().put("id", id).put("title", player.mediaMetadata.title?.toString())
            .put("artist", player.mediaMetadata.artist?.toString()).put("album", player.mediaMetadata.albumTitle?.toString())
            .put("playing", player.playWhenReady).put("duration", player.duration.coerceAtLeast(0))
            .put("position", player.currentPosition).put("previous", player.hasPreviousMediaItem())
            .put("next", player.hasNextMediaItem())
    }

    private fun requireAccount() = api.account ?: error("Choose a listener")

    private suspend fun player(): MediaController = suspendCancellableCoroutine { continuation ->
        controller.addListener({
            if (continuation.isActive) {
                try { continuation.resume(controller.get()) }
                catch (e: Exception) { continuation.resumeWithException(e) }
            }
        }, mainExecutor)
    }

    private suspend fun send(action: String, arguments: Bundle = Bundle.EMPTY): Boolean {
        val future = player().sendCustomCommand(SessionCommand(action, Bundle.EMPTY), arguments)
        return suspendCancellableCoroutine { continuation ->
            future.addListener({
                if (continuation.isActive) {
                    try {
                        val result = future.get()
                        check(result.resultCode == SessionResult.RESULT_SUCCESS) {
                            result.extras.getString("error") ?: "Playback failed"
                        }
                        continuation.resume(true)
                    } catch (e: Exception) { continuation.resumeWithException(e) }
                }
            }, mainExecutor)
        }
    }

    override fun onDestroy() {
        fileCallback?.onReceiveValue(null)
        if (controllerConnection.isInitialized()) MediaController.releaseFuture(controller)
        if (::web.isInitialized) {
            getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networkChanges)
            web.destroy()
        }
        super.onDestroy()
    }

    companion object {
        /** Trill's colours need color-mix(). Popovers came later, and app.js stands in for them. */
        private const val OLDEST_WEBVIEW = 111
        const val OPEN_NOW_PLAYING = "com.trillplayer.android.NOW_PLAYING"
        private const val ORIGIN = "https://trill.invalid"
        private val MICROPHONE = arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE)
        private val VOLUME_KEYS = setOf(KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN, KeyEvent.KEYCODE_VOLUME_MUTE)

        private fun local(uri: Uri) = uri.scheme == "https" && uri.host == "trill.invalid" && uri.port in listOf(-1, 443)

        private fun route(path: String): String {
            val url = ORIGIN.toHttpUrl().resolve(path) ?: error("Invalid Trill request")
            require(url.host == "trill.invalid" && url.scheme == "https" && url.port == 443 &&
                (url.encodedPath.startsWith("/api/") || url.encodedPath == "/jsonrpc.js")) { "Invalid Trill request" }
            return url.encodedPath + (url.encodedQuery?.let { "?$it" } ?: "")
        }

        private fun result(status: Int, body: String) = JSONObject().put("status", status).put("body", body)

        private fun unavailable() = WebResourceResponse("text/plain", "UTF-8", 404, "Unavailable", emptyMap(),
            ByteArrayInputStream(byteArrayOf()))
    }
}
