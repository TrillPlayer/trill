package com.trillplayer.android

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.SystemClock
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import okhttp3.Cache
import okhttp3.Dns
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.Proxy
import java.net.SocketTimeoutException
import java.net.URI
import java.net.UnknownHostException
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.TimeUnit
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal class AwayFromHome : IOException("Home Trill is unavailable")

private data class HomeNetwork(val network: Network, val vpn: Boolean) {
    fun allows(address: InetAddress): Boolean =
        address.isSiteLocalAddress || vpn && address.isTailnetAddress()

    fun addresses(host: String): List<InetAddress> =
        network.getAllByName(host).filter(::allows)
}

internal fun InetAddress.isTailnetAddress(): Boolean {
    val bytes = address
    return when (bytes.size) {
        4 -> bytes[0] == 100.toByte() && bytes[1].toInt() in 64..127
        16 -> bytes.take(6) == listOf(0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0).map(Int::toByte)
        else -> false
    }
}

internal data class Account(val server: String, val id: Long, val name: String) {
    val key: String get() = digest("$server|$id")
    /** Nobody signed in (a TV used anonymously): the player's parental rules apply. */
    val guest: Boolean get() = id == GUEST
    val demo: Boolean get() = server == Demo.SERVER
}

internal const val GUEST = 0L

internal fun digest(input: String): String =
    MessageDigest.getInstance("SHA-256").digest(input.toByteArray()).joinToString("") { "%02x".format(it) }

internal class TrillConnection(private val context: Context) {
    private val prefs = context.getSharedPreferences("connection", Context.MODE_PRIVATE)
    private val networkManager = context.getSystemService(ConnectivityManager::class.java)
    private val json = "application/json".toMediaType()
    // Names this device in the server's activity log.
    private val deviceName = Uri.encode(phonePlayerName(context))

    init {
        // Covers and artist pictures, kept as long as the server says
        // (WebView doesn't cache what the app fetches for it).
        if (httpCache == null) httpCache = Cache(java.io.File(context.cacheDir, "http"), 64L shl 20)
    }

    val account: Account?
        get() {
            val server = prefs.getString("server", null) ?: return null
            return Account(server, prefs.getLong("id", 0), prefs.getString("name", "").orEmpty())
        }

    val address: String? get() = prefs.getString("address", null) ?: account?.server

    /** How to reach Trill away from home, if this device has been paired. */
    private val remotePairing: RemotePairing?
        get() = prefs.getString("remote", null)?.let { runCatching { unprotect(it) }.getOrNull() }?.let(RemotePairing::fromJson)

    init {
        RemoteTunnel.configure(remotePairing)
        RemoteTunnel.onRevoked = {
            prefs.edit().remove("remote").apply()
            RemoteTunnel.configure(null)
        }
    }

    /**
     * At home and signed in: if Trill offers remote access, pair this device
     * once so it can reach Trill through the relay when away.
     */
    @Synchronized
    fun ensureRemote(account: Account, freshLogin: Boolean = false) {
        if (account.guest || account.demo || !atHome()) return
        remotePairing?.let { pairing ->
            // Keep the relay's address up to date (it can move); a server
            // with a different key means pairing again.
            val info = request(account.server, "/api/remote", cookie(account)).use { responseJson(it) }
            if (!info.optBoolean("enabled")) return
            val relay = info.optString("relay")
            val server = info.optString("server")
            val fingerprint = info.optString("fingerprint")
            // Only an admin receives the device list. A revoked door key never
            // reaches the inner TLS handshake, so the tunnel cannot tell us it
            // was revoked. Replace it only after a new sign-in at home.
            val devices = info.optJSONArray("devices")
            val revoked = freshLogin && !info.optBoolean("remote") && fingerprint == pairing.fingerprint &&
                devices != null && (0 until devices.length()).none {
                    devices.getJSONObject(it).getLong("id") == pairing.device
                }
            if (revoked || (fingerprint.isNotEmpty() && fingerprint != pairing.fingerprint)) {
                prefs.edit().remove("remote").apply()
                RemoteTunnel.configure(null)
                if (revoked) lastPairAttempt = 0L
            } else {
                if (relay.isNotEmpty() && server.isNotEmpty() && (relay != pairing.relay || server != pairing.server)) {
                    val moved = pairing.copy(relay = relay, server = server)
                    prefs.edit().putString("remote", protect(moved.toJson())).apply()
                    RemoteTunnel.configure(moved)
                }
                return
            }
        }
        val now = SystemClock.elapsedRealtime()
        if (now - lastPairAttempt < 6 * 60 * 60 * 1000L && lastPairAttempt != 0L) return
        lastPairAttempt = now
        val info = request(account.server, "/api/remote", cookie(account)).use { responseJson(it) }
        if (!info.optBoolean("enabled") || info.optBoolean("remote")) return
        val body = JSONObject().put("name", android.os.Build.MODEL)
        val paired = request(account.server, "/api/remote/pair", cookie(account), "POST", body).use { responseJson(it) }
        val pairing = RemotePairing(paired.getString("relay"), paired.getString("server"), paired.getString("fingerprint"),
            paired.getString("token"), paired.getLong("device_id"), paired.getString("door"))
        prefs.edit().putString("remote", protect(pairing.toJson())).apply()
        RemoteTunnel.configure(pairing)
    }

    /** Is Trill reachable directly (at home, or over a VPN)? */
    private fun atHome(): Boolean = SystemClock.elapsedRealtime() >= awayUntil && runCatching { homeNetwork() }.isSuccess

    private fun markAway() {
        awayUntil = SystemClock.elapsedRealtime() + 60_000
    }

    fun rememberAddress(address: String?) {
        prefs.edit().putString("address", address).apply()
    }

    val playerId: String
        get() = prefs.getString("player", null) ?: synchronized(TrillConnection::class.java) {
            prefs.getString("player", null) ?: ByteArray(6).also {
                SecureRandom().nextBytes(it)
                it[0] = 2
            }.joinToString(":") { "%02x".format(it) }.also { prefs.edit().putString("player", it).commit() }
        }

    fun verifyServer(input: String): String {
        val address = input.trim()
        val absolute = if ("://" in address) address else "http://$address"
        val authority = runCatching { URI(absolute).rawAuthority }.getOrNull()
        val url = absolute.toHttpUrlOrNull()
        require(authority != null && url != null && !authority.endsWith(':')) {
            "Enter a server hostname or IP address"
        }
        require('@' !in authority && url.encodedPath == "/" &&
            url.query == null && url.fragment == null) { "Enter the server address without a path" }
        val resolved = if (!url.isHttps && ':' !in authority.substringAfterLast(']')) {
            url.newBuilder().port(9000).build()
        } else url
        val canonical = resolved.toString().removeSuffix("/")
        // OkHttp drops its scheme's default port. Keep an explicitly entered :80
        // distinguishable from the Trill default when the address is edited again.
        return if (!resolved.isHttps && resolved.port == 80) "$canonical:80" else canonical
    }

    /**
     * The current network, recognisably: its gateway and its own subnet. A
     * network where Trill was reached directly is remembered, so the app
     * goes back to the direct route there instead of staying on the relay.
     */
    private fun networkMark(network: Network): String? {
        val link = networkManager.getLinkProperties(network) ?: return null
        val gateway = link.routes.firstOrNull { it.isDefaultRoute && it.gateway != null }?.gateway?.hostAddress ?: return null
        val subnet = link.linkAddresses.firstOrNull { it.address is java.net.Inet4Address }?.let { "${it.address.hostAddress}/${it.prefixLength}" }
            ?: return null
        return "$gateway|$subnet"
    }

    private fun knownHomes(): Set<String> = prefs.getStringSet("direct_networks", emptySet()) ?: emptySet()

    /** Is the phone on a network where it has reached Trill directly before? */
    fun onKnownHomeNetwork(): Boolean = runCatching {
        val route = homeNetwork()
        !route.vpn && networkMark(route.network) in knownHomes()
    }.getOrDefault(false)

    fun homeAddress(server: String): Pair<Network, String> {
        val url = server.toHttpUrl()
        try {
            // Away recently: don't keep probing, unless this is a network
            // where Trill has been reached directly.
            if (SystemClock.elapsedRealtime() < awayUntil && RemoteTunnel.paired && !onKnownHomeNetwork()) throw AwayFromHome()
            val route = homeNetwork()
            val host = route.addresses(url.host).firstOrNull()?.hostAddress ?: throw AwayFromHome()
            if (RemoteTunnel.paired && !reachable(route.network, host, url.port)) throw AwayFromHome()
            if (!route.vpn) networkMark(route.network)?.let { mark ->
                val homes = knownHomes()
                if (mark !in homes) prefs.edit().putStringSet("direct_networks", (homes + mark).toList().takeLast(8).toSet()).apply()
            }
            awayUntil = 0L
            return route.network to host
        } catch (away: AwayFromHome) {
            if (!RemoteTunnel.paired) throw away
            markAway()
            // The phone's player connects to Trill's player port and fetches
            // audio from its web port, both through the tunnel.
            RemoteTunnel.start(url.port, PLAYER_PORT)
            val network = networkManager.activeNetwork ?: throw away
            return network to RemoteTunnel.host
        }
    }

    private fun reachable(network: Network, host: String, port: Int): Boolean = runCatching {
        network.socketFactory.createSocket().use { it.connect(java.net.InetSocketAddress(host, port), 1_500) }
    }.isSuccess

    private fun homeNetwork(): HomeNetwork {
        val network = networkManager.activeNetwork ?: throw AwayFromHome()
        val capabilities = networkManager.getNetworkCapabilities(network) ?: throw AwayFromHome()
        val vpn = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        if (!vpn && !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) &&
            !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) throw AwayFromHome()
        return HomeNetwork(network, vpn)
    }

    suspend fun discoverServers(): JSONArray = coroutineScope {
        val route = homeNetwork()
        if (route.vpn) return@coroutineScope JSONArray()
        val network = route.network
        val destinations = buildSet {
            add(InetAddress.getByAddress(byteArrayOf(-1, -1, -1, -1)))
            for (link in networkManager.getLinkProperties(network)?.linkAddresses.orEmpty()) {
                val ip = link.address as? Inet4Address ?: continue
                if (link.prefixLength !in 1..30) continue
                val address = ip.address
                for (i in address.indices) {
                    val hostBits = (8 * (i + 1) - link.prefixLength).coerceIn(0, 8)
                    address[i] = (address[i].toInt() or ((1 shl hostBits) - 1)).toByte()
                }
                add(InetAddress.getByAddress(address))
            }
        }
        val candidates = linkedSetOf<String>()
        DatagramSocket().use { socket ->
            network.bindSocket(socket)
            socket.broadcast = true
            val request = "eJSON\u0000".toByteArray(Charsets.US_ASCII)
            for (destination in destinations) {
                try {
                    socket.send(DatagramPacket(request, request.size, destination, 3483))
                } catch (_: IOException) {
                    // A network may allow its subnet broadcast but reject the limited broadcast.
                }
            }
            val buffer = ByteArray(512)
            val deadline = SystemClock.elapsedRealtime() + 1100
            while (candidates.size < 8) {
                val remaining = deadline - SystemClock.elapsedRealtime()
                if (remaining <= 0) break
                socket.soTimeout = remaining.toInt()
                val packet = DatagramPacket(buffer, buffer.size)
                try {
                    socket.receive(packet)
                } catch (_: SocketTimeoutException) {
                    break
                }
                if (packet.port != 3483 || !packet.address.isSiteLocalAddress ||
                    packet.length !in 7..11 || String(buffer, 0, 5, Charsets.US_ASCII) != "EJSON" ||
                    buffer[5].toInt() != packet.length - 6) continue
                val port = String(buffer, 6, packet.length - 6, Charsets.US_ASCII).toIntOrNull() ?: continue
                if (port in 1..65535) candidates.add("http://${packet.address.hostAddress}:$port")
            }
        }
        val servers = candidates.map { address ->
            async {
                // Other SlimProto servers answer broadcasts too. Check the Trill API before offering one.
                try {
                    val request = Request.Builder().url("$address/api/people").build()
                    val call = clientFor(route).newCall(request)
                    call.timeout().timeout(1600, TimeUnit.MILLISECONDS)
                    call.execute().use { response ->
                        if (!response.isSuccessful) return@use null
                        val data = JSONObject(response.peekBody(64 * 1024L).string())
                        val name = data.optString("server_name")
                        if (name.isBlank() || data.optJSONArray("people") == null) null
                        else JSONObject().put("name", name).put("address", address)
                    }
                } catch (_: IOException) {
                    null
                } catch (_: JSONException) {
                    null
                }
            }
        }.awaitAll().filterNotNull()
        JSONArray(servers.sortedBy { it.optString("name") })
    }

    private fun request(server: String, path: String, cookie: String? = null, method: String = "GET",
                        body: JSONObject? = null, headers: Map<String, String> = emptyMap(),
                        requestBody: RequestBody? = body?.toString()?.toRequestBody(json)): Response {
        if (server == Demo.SERVER) return Demo.answer(context, path, method, requestBody)
        val destination = server.toHttpUrl()
        val url = destination.resolve(path) ?: throw IOException("Invalid Trill request")
        require(url.scheme == destination.scheme && url.host == destination.host && url.port == destination.port) {
            "Invalid Trill request"
        }
        val request = Request.Builder().url(url).header("User-Agent", "Trill Android")
            .header("X-Trill-Device", deviceName)
        cookie?.let { request.header("Cookie", it) }
        headers.forEach { (name, value) -> request.header(name, value) }
        // Only pictures go in the disk cache, never anyone's data.
        if (!(path.startsWith("/music/") || path.startsWith("/imageproxy/") || path.startsWith("/icons/"))) {
            request.header("Cache-Control", "no-store")
        }
        val call = request.method(method, requestBody).build()
        if (SystemClock.elapsedRealtime() >= awayUntil || !RemoteTunnel.paired) {
            try {
                return clientFor(homeNetwork()).newCall(call).execute()
            } catch (e: IOException) {
                // Couldn't connect at all (away, or on someone else's Wi-Fi):
                // nothing was sent, so it's safe to go through the relay instead.
                val unreached = e is AwayFromHome || e is java.net.ConnectException || e is UnknownHostException ||
                    e is java.net.NoRouteToHostException || (e is SocketTimeoutException && e.message?.contains("connect") == true)
                if (!unreached || !RemoteTunnel.paired) throw e
                markAway()
            }
        }
        return remoteClient().newCall(call).execute()
    }

    private fun responseJson(response: Response): JSONObject {
        val raw = response.body?.string().orEmpty()
        if (!response.isSuccessful) {
            val message = runCatching { JSONObject(raw).optString("error") }.getOrDefault("")
            throw IOException(message.ifBlank { "Trill returned HTTP ${response.code}" })
        }
        return JSONObject(raw)
    }

    fun people(server: String): List<JSONObject> = request(server, "/api/people").use {
        responseJson(it).optJSONArray("people").objects().filter { person -> person.optString("role") in setOf("admin", "adult") }
    }

    fun webRequest(server: String, path: String, method: String = "GET", body: RequestBody? = null): Response {
        val profile = account?.takeIf { it.server == server }
        return request(server, path, profile?.let(::cookie), method, requestBody = body)
    }

    // Capture stays on the direct home connection, even if a relay is paired.
    // The WebView never receives the session cookie or chooses a socket URL.
    private fun shareRequest(account: Account, path: String, room: JSONObject? = null): Request {
        val session = cookie(account) ?: throw IOException("Sign in as a household adult to share audio")
        val url = account.server.toHttpUrl().newBuilder().encodedPath("/api/audio-share/$path")
            .addQueryParameter("from", playerId)
        if (room != null) {
            url.addQueryParameter("id", room.getString("id"))
            url.addQueryParameter("group", room.getString("group"))
        }
        return Request.Builder().url(url.build()).header("Cookie", session)
            .header("User-Agent", "Trill Android").header("Cache-Control", "no-store").build()
    }

    fun shareTargets(account: Account): JSONArray {
        val request = shareRequest(account, "targets")
        return clientFor(homeNetwork()).newCall(request).execute().use {
            when (it.code) {
                401 -> throw IOException("Sign in as a household adult to share audio")
                403 -> throw IOException("Connect to your home network to share audio")
                404 -> throw IOException("Update your Trill server to share audio")
            }
            responseJson(it).getJSONArray("rooms")
        }
    }

    fun shareSocket(account: Account, room: JSONObject, listener: okhttp3.WebSocketListener): okhttp3.WebSocket {
        val request = shareRequest(account, "stream", room)
        return clientFor(homeNetwork()).newBuilder().pingInterval(5, TimeUnit.SECONDS)
            .retryOnConnectionFailure(false).build().newWebSocket(request, listener)
    }

    fun login(server: String, id: Long, pin: String): Account {
        val body = JSONObject().put("user_id", id).put("pin", pin)
        return request(server, "/api/login", method = "POST", body = body).use {
            val person = responseJson(it).getJSONObject("user")
            require(person.optString("role") in setOf("admin", "adult")) { "Use a household adult account" }
            val cookie = it.headers("Set-Cookie").firstOrNull()?.substringBefore(';')
                ?: throw IOException("Trill did not return a session")
            val account = Account(server, id, person.getString("name"))
            check(prefs.edit().putString("server", server).putLong("id", id).putString("name", account.name)
                .putString("session", protect(cookie)).commit()) { "Couldn’t save the Trill session" }
            account
        }
    }

    /** Use the server without signing in; Trill applies the player's own rules. */
    fun useWithoutSigningIn(server: String): Account {
        logout()
        check(prefs.edit().putString("server", server).putLong("id", GUEST).putString("name", "").remove("session").commit()) {
            "Couldn’t save the Trill server"
        }
        return Account(server, GUEST, "")
    }

    /** Sign in to the demo, which [Demo.install] has put on this phone. */
    fun useDemo() {
        logout()
        check(prefs.edit().putString("server", Demo.SERVER).putString("address", Demo.SERVER).putLong("id", 1).putString("name", "Demo")
            .commit()) { "Couldn’t save the demo" }
    }

    fun logout() {
        val current = account ?: return
        if (!current.guest) runCatching { request(current.server, "/api/logout", cookie(current), "POST", JSONObject()).close() }
        prefs.edit().remove("server").remove("id").remove("name").remove("session").apply()
    }

    private fun cookie(account: Account): String? {
        if (account != this.account) throw IOException("Listener changed")
        if (account.guest || account.demo) return null
        val sealed = prefs.getString("session", null) ?: throw IOException("Sign in to Trill")
        // A session this install's key can't open (restored from a backup, or
        // copied from another install) means signing in again, not a crash.
        return runCatching { unprotect(sealed) }.getOrElse {
            prefs.edit().remove("server").remove("id").remove("name").remove("session").apply()
            throw IOException("Sign in to Trill again")
        }
    }

    fun rpc(account: Account, player: String, vararg command: Any): JSONObject {
        val body = JSONObject().put("id", 1).put("method", "slim.request")
            .put("params", JSONArray().put(player).put(JSONArray(command.toList())))
        return request(account.server, "/jsonrpc.js", cookie(account), "POST", body).use {
            val reply = responseJson(it)
            if (reply.has("error")) throw IOException(reply.get("error").toString())
            reply.getJSONObject("result")
        }
    }

    fun thumbnail(account: Account, id: Long): ByteArray? =
        playbackArtwork(account, "/music/$id/cover_440x440_m.jpg")

    fun playbackArtwork(account: Account, source: String): ByteArray? {
        val uri = Uri.parse(source)
        val path = when {
            source.startsWith("/imageproxy/") || source.startsWith("/music/") || source.startsWith("/icons/") -> source
            uri.scheme == "https" || uri.scheme == "http" -> "/imageproxy/${Uri.encode(source)}/image_440x440_m.png"
            else -> return null
        }
        return request(account.server, path, cookie(account)).use { response ->
            if (response.isSuccessful) response.body?.source()?.let { source ->
                if (source.request(512L * 1024 + 1)) null else source.readByteArray()
            } else null
        }
    }

    fun manifest(account: Account, kind: String, id: Long): JSONObject? =
        request(account.server, "/api/mobile/v1/download/$kind/$id", cookie(account)).use {
            responseJson(it).optJSONObject("download")
        }

    fun media(account: Account, id: Long, revision: String, offset: Long): Response =
        request(account.server, "/api/mobile/v1/media/$id", cookie(account),
            headers = if (offset == 0L) emptyMap() else mapOf("Range" to "bytes=$offset-", "If-Range" to revision))

    fun savePosition(account: Account, id: Long, payload: JSONObject): Pair<Boolean, JSONObject> =
        request(account.server, "/api/mobile/v1/books/$id/position", cookie(account), "PUT", payload).use {
            if (it.code == 409) return false to JSONObject(it.body!!.string())
            true to responseJson(it)
        }

    companion object {
        private var lastRoute: HomeNetwork? = null
        private var lastClient: OkHttpClient? = null
        private var remote: OkHttpClient? = null
        @Volatile private var awayUntil = 0L
        @Volatile private var lastPairAttempt = 0L
        @Volatile private var httpCache: Cache? = null
        internal const val PLAYER_PORT = 3483

        @Synchronized
        private fun remoteClient(): OkHttpClient = remote ?: OkHttpClient.Builder()
            .cache(httpCache)
            .proxy(Proxy.NO_PROXY)
            .socketFactory(RemoteTunnel.socketFactory())
            .followRedirects(false)
            .followSslRedirects(false)
            .connectTimeout(15, TimeUnit.SECONDS)
            .readTimeout(30, TimeUnit.SECONDS) // longer than the quiet between /events
            .build().also { remote = it }

        @Synchronized
        private fun clientFor(route: HomeNetwork): OkHttpClient {
            lastClient?.takeIf { lastRoute == route }?.let { return it }
            lastClient?.connectionPool?.evictAll()
            val client = OkHttpClient.Builder()
                .cache(httpCache)
                .proxy(Proxy.NO_PROXY)
                .socketFactory(route.network.socketFactory)
                .addInterceptor { chain ->
                    // OkHttp skips the DNS lookup below for IP literals.
                    val request = chain.request()
                    val host = request.url.host
                    if (!request.url.isHttps && (':' in host || host.all { it in '0'..'9' || it == '.' }) &&
                        !route.allows(InetAddress.getByName(host))) {
                        throw AwayFromHome()
                    }
                    // Trill says something every 20 seconds when there's no news.
                    val events = request.url.encodedPath == "/events"
                    (if (events) chain.withReadTimeout(50, TimeUnit.SECONDS) else chain).proceed(request)
                }
                .dns(object : Dns {
                    override fun lookup(hostname: String) =
                        route.addresses(hostname)
                            .ifEmpty { throw UnknownHostException("Trill needs a private address on your home network or VPN") }
                })
                .followRedirects(false)
                .followSslRedirects(false)
                .connectTimeout(4, TimeUnit.SECONDS)
                .readTimeout(15, TimeUnit.SECONDS)
                .build()
            lastRoute = route
            lastClient = client
            return client
        }
    }

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        return (store.getKey("trill-session", null) as? SecretKey) ?: KeyGenerator
            .getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
                init(KeyGenParameterSpec.Builder("trill-session", KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
            }.generateKey()
    }

    private fun protect(value: String): String {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()) }
        return listOf(cipher.iv, cipher.doFinal(value.toByteArray())).joinToString(".") { Base64.encodeToString(it, Base64.NO_WRAP) }
    }

    private fun unprotect(value: String): String {
        val (iv, encrypted) = value.split('.').map { Base64.decode(it, Base64.NO_WRAP) }
        return Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv)) }
            .doFinal(encrypted).decodeToString()
    }
}

internal fun JSONArray?.objects(): List<JSONObject> =
    if (this == null) emptyList() else (0 until length()).mapNotNull(::optJSONObject)
