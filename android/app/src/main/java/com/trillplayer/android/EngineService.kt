package com.trillplayer.android

import android.app.Service
import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.provider.Settings
import kotlin.concurrent.thread

internal fun phonePlayerName(context: Context): String {
    val setting = runCatching { Settings.Global.getString(context.contentResolver, "device_name") }.getOrNull()
    var name = setting.orEmpty().filterNot(Char::isISOControl).trim().ifBlank { Build.MODEL }
        .ifBlank { "Trill Android" }
    while (name.toByteArray().size > 63) {
        name = name.dropLast(Character.charCount(name.codePointBefore(name.length)))
    }
    return name
}

/** Runs the libtrill SlimProto player in its own process. */
class EngineService : Service() {
    private var rust: RustLibrary? = null
    private var worker: Thread? = null
    private val main = Handler(Looper.getMainLooper())
    private val messenger = Messenger(Handler(Looper.getMainLooper(), ::receive))

    override fun onBind(intent: Intent) = messenger.binder

    @Suppress("DEPRECATION")
    private fun receive(message: Message): Boolean {
        when (message.what) {
            START -> {
                if (worker?.isAlive == true) return true
                val host = message.data.getString("host") ?: return true
                val id = message.data.getString("id") ?: return true
                val name = phonePlayerName(this)
                val result = message.replyTo
                val network = message.data.getParcelable<Network>("network")
                if (network == null || !bindRoute(network)) {
                    result?.send(Message.obtain(null, FAILED))
                    return true
                }
                try {
                    rust = rust ?: RustLibrary()
                    rust?.prepare()
                    rust?.updateRoute(host)
                    message.data.getString("files")?.let { rust?.localFiles(it) }
                } catch (_: LinkageError) {
                    getSystemService(ConnectivityManager::class.java).bindProcessToNetwork(null)
                    result?.send(Message.obtain(null, FAILED))
                    return true
                }
                worker = thread(name = "Trill SlimProto") {
                    // This thread feeds the audio device: if Android lets it
                    // wait too long, the device runs dry and the sound breaks up.
                    runCatching { android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_AUDIO) }
                    var failed = false
                    try {
                        failed = rust?.run(host, id, name.toByteArray()) != 0
                    } finally {
                        main.post {
                            worker = null
                            getSystemService(ConnectivityManager::class.java).bindProcessToNetwork(null)
                            if (failed) runCatching { result?.send(Message.obtain(null, FAILED)) }
                        }
                    }
                }
                val player = worker
                val library = rust
                // Trill's commands reach the player first. Passing them on lets the
                // app keep up without asking Trill how things are all the time.
                if (result != null && library != null) thread(name = "Trill player changes", isDaemon = true) {
                    var seen = 0
                    while (player?.isAlive == true) {
                        seen = library.waitChange(seen)
                        if (runCatching { result.send(Message.obtain(null, CHANGED)) }.isFailure) break
                    }
                }
                result?.send(Message.obtain(null, STARTED))
            }
            STOP -> rust?.stop()
            LOCAL_FILES -> message.data.getString("files")?.let { files ->
                try { rust?.localFiles(files) } catch (_: LinkageError) {}
            }
            ROUTE -> if (worker?.isAlive == true) {
                val network = message.data.getParcelable<Network>("network")
                val host = message.data.getString("host")
                rust?.updateRoute(if (network != null && bindRoute(network)) host else {
                    bindRoute(null)
                    null
                })
            }
            else -> return false
        }
        return true
    }

    private fun bindRoute(network: Network?) =
        getSystemService(ConnectivityManager::class.java).bindProcessToNetwork(network)

    override fun onDestroy() {
        rust?.stop()
        super.onDestroy()
    }

    companion object {
        const val START = 1
        const val STOP = 2
        const val STARTED = 3
        const val FAILED = 4
        const val ROUTE = 5
        const val LOCAL_FILES = 6
        const val CHANGED = 7
    }
}
