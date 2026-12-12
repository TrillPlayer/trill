package com.trillplayer.android

import org.json.JSONObject
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.SocketFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager
import kotlin.concurrent.thread

/** What pairing at home gave this device, to reach Trill through the relay. */
internal data class RemotePairing(
    val relay: String, val server: String, val fingerprint: String, val token: String,
    val device: Long, val door: String,
) {
    fun toJson(): String = JSONObject().put("relay", relay).put("server", server)
        .put("fingerprint", fingerprint).put("token", token).put("device", device).put("door", door).toString()

    /** The relay's front door: proof that this is a paired device, good for one connection. */
    fun greeting(): String {
        val time = System.currentTimeMillis() / 1000
        val nonce = ByteArray(16).also { SecureRandom().nextBytes(it) }.hex()
        val mac = Mac.getInstance("HmacSHA256").apply { init(SecretKeySpec(door.unhex(), "HmacSHA256")) }
        val proof = mac.doFinal("trill-relay|$server|$device|$time|$nonce".toByteArray()).hex()
        return "TRILL-CLIENT 2 $server $device $time $nonce $proof\n"
    }

    companion object {
        fun fromJson(raw: String): RemotePairing? = runCatching {
            val o = JSONObject(raw)
            RemotePairing(o.getString("relay"), o.getString("server"), o.getString("fingerprint"), o.getString("token"),
                o.getLong("device"), o.getString("door"))
        }.getOrNull()
    }
}

private fun ByteArray.hex() = joinToString("") { "%02x".format(it) }
private fun String.unhex() = chunked(2).map { it.toInt(16).toByte() }.toByteArray()

/**
 * Away from home, Trill is reached through the relay. Everything in the app
 * (web requests, the phone's player and its audio stream) connects to this
 * device's loopback address on Trill's own ports; each connection is carried
 * to Trill over TLS, checked against the certificate fingerprint from pairing.
 */
internal object RemoteTunnel {
    @Volatile private var pairing: RemotePairing? = null
    private val slots = java.util.concurrent.Semaphore(32)
    private val active = mutableSetOf<Socket>()
    private val listeners = mutableMapOf<Int, ServerSocket>()
    private val loopback: InetAddress = InetAddress.getByName("127.0.0.1")
    @Volatile private var tls: Pair<String, SSLContext>? = null
    /** Called when Trill no longer knows this device (it was removed). */
    @Volatile var onRevoked: (() -> Unit)? = null

    val host: String get() = loopback.hostAddress!!

    @Synchronized
    fun configure(p: RemotePairing?) {
        if (p == pairing) return
        stop()
        pairing = p
        tls = null
    }

    val paired: Boolean get() = pairing != null

    /** Listen on these ports (Trill's web and player ports) until stopped. */
    @Synchronized
    fun start(vararg ports: Int) {
        if (pairing == null) throw IOException("This device isn't set up to reach Trill away from home")
        for (port in ports) {
            if (listeners[port]?.isClosed == false) continue
            val socket = ServerSocket()
            socket.reuseAddress = true
            socket.bind(InetSocketAddress(loopback, port), 16)
            listeners[port] = socket
            thread(name = "Trill tunnel $port", isDaemon = true) {
                while (!socket.isClosed) {
                    val local = runCatching { socket.accept() }.getOrNull() ?: break
                    synchronized(this@RemoteTunnel) {
                        if (socket.isClosed || !slots.tryAcquire()) {
                            local.close()
                        } else {
                            active.add(local)
                            thread(name = "Trill tunnel", isDaemon = true) {
                                try {
                                    carry(local, port)
                                } finally {
                                    synchronized(this@RemoteTunnel) { active.remove(local) }
                                    slots.release()
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    @Synchronized
    fun stop() {
        listeners.values.forEach { runCatching { it.close() } }
        listeners.clear()
        active.forEach { runCatching { it.close() } }
    }

    /** Sockets that reach Trill's port through the tunnel, whatever address they're asked for. */
    fun socketFactory(): SocketFactory = object : SocketFactory() {
        override fun createSocket(): Socket = object : Socket() {
            override fun connect(endpoint: SocketAddress?, timeout: Int) {
                val port = (endpoint as? InetSocketAddress)?.port ?: throw IOException("Invalid Trill address")
                start(port)
                super.connect(InetSocketAddress(loopback, port), timeout)
            }
        }
        override fun createSocket(host: String?, port: Int) = createSocket().apply { connect(InetSocketAddress(host, port)) }
        override fun createSocket(host: String?, port: Int, localHost: InetAddress?, localPort: Int) = createSocket(host, port)
        override fun createSocket(host: InetAddress?, port: Int) = createSocket().apply { connect(InetSocketAddress(host, port)) }
        override fun createSocket(address: InetAddress?, port: Int, localAddress: InetAddress?, localPort: Int) = createSocket(address, port)
    }

    private fun context(p: RemotePairing): SSLContext {
        tls?.takeIf { it.first == p.fingerprint }?.let { return it.second }
        val pinned = object : X509TrustManager {
            override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) =
                throw CertificateException("Not a server")
            override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
                val leaf = chain?.firstOrNull() ?: throw CertificateException("No certificate")
                val seen = MessageDigest.getInstance("SHA-256").digest(leaf.encoded).joinToString("") { "%02x".format(it) }
                if (!MessageDigest.isEqual(seen.toByteArray(), p.fingerprint.lowercase().toByteArray())) {
                    throw CertificateException("This isn't your Trill server")
                }
            }
            override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
        }
        val context = SSLContext.getInstance("TLSv1.3").apply { init(null, arrayOf(pinned), null) }
        tls = p.fingerprint to context
        return context
    }

    private fun carry(local: Socket, port: Int) {
        val p = pairing ?: return local.close()
        val raw = Socket()
        var remote: Socket = raw
        try {
            local.tcpNoDelay = true
            val (relayHost, relayPort) = p.relay.substringBeforeLast(':') to (p.relay.substringAfterLast(':').toIntOrNull() ?: 7443)
            synchronized(this) {
                if (local.isClosed || p != pairing) return
                active.add(raw)
            }
            raw.tcpNoDelay = true
            raw.keepAlive = true
            raw.connect(InetSocketAddress(relayHost, relayPort), 8_000)
            raw.soTimeout = 15_000
            raw.getOutputStream().write(p.greeting().toByteArray())
            val joined = readLine(raw.getInputStream())
            if (joined != "OK") throw IOException(if (joined == "ERR offline") "Trill isn't connected to the relay" else "The relay said: $joined")
            val secure = context(p).socketFactory.createSocket(raw, relayHost, relayPort, true) as SSLSocket
            secure.enabledProtocols = arrayOf("TLSv1.3")
            secure.startHandshake()
            remote = secure
            secure.outputStream.write("${p.token} $port\n".toByteArray())
            secure.outputStream.flush()
            val answer = readLine(secure.inputStream)
            if (answer == "ERR unknown device") onRevoked?.invoke()
            if (answer != "OK") throw IOException("Trill refused this device: $answer")
            raw.soTimeout = 0
            val up = thread(isDaemon = true) { pump(local.getInputStream(), secure.outputStream) { runCatching { secure.shutdownOutput() } } }
            pump(secure.inputStream, local.getOutputStream()) { runCatching { local.shutdownOutput() } }
            local.close()
            up.join()
        } catch (_: IOException) {
        } finally {
            synchronized(this) { active.remove(raw) }
            runCatching { remote.close() }
            runCatching { local.close() }
        }
    }

    private fun readLine(input: InputStream): String {
        val out = StringBuilder()
        while (out.length < 256) {
            val b = input.read()
            if (b < 0) throw IOException("The relay closed the connection")
            if (b == '\n'.code) return out.toString()
            out.append(b.toChar())
        }
        throw IOException("Unexpected answer from the relay")
    }

    private fun pump(input: InputStream, output: OutputStream, done: () -> Unit) {
        val buffer = ByteArray(16 * 1024)
        try {
            while (true) {
                val n = input.read(buffer)
                if (n < 0) break
                output.write(buffer, 0, n)
                output.flush()
            }
        } catch (_: IOException) {
        } finally {
            done()
        }
    }
}
