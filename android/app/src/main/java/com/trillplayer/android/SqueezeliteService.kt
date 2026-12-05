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
import org.lyrion.squeezelite.Library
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

class SqueezeliteService : Service() {
    private var engine: Library? = null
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
                    if (BuildConfig.RUST_PLAYER) {
                        rust = rust ?: RustLibrary()
                        rust?.prepare()
                        rust?.updateRoute(host)
                    } else {
                        engine = engine ?: Library()
                    }
                } catch (_: LinkageError) {
                    getSystemService(ConnectivityManager::class.java).bindProcessToNetwork(null)
                    result?.send(Message.obtain(null, FAILED))
                    return true
                }
                worker = thread(name = "Trill SlimProto") {
                    var failed = false
                    try {
                        if (BuildConfig.RUST_PLAYER) {
                            failed = rust?.run(host, id, name.toByteArray()) != 0
                        } else {
                            engine?.start(host, id, name, 0, 1, 2, 0, 0, 0)
                        }
                    } finally {
                        main.post {
                            worker = null
                            getSystemService(ConnectivityManager::class.java).bindProcessToNetwork(null)
                            if (failed) runCatching { result?.send(Message.obtain(null, FAILED)) }
                        }
                    }
                }
                result?.send(Message.obtain(null, STARTED))
            }
            STOP -> {
                engine?.stop()
                rust?.stop()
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
        engine?.stop()
        rust?.stop()
        super.onDestroy()
    }

    companion object {
        const val START = 1
        const val STOP = 2
        const val STARTED = 3
        const val FAILED = 4
        const val ROUTE = 5
    }
}
