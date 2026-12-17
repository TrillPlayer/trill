package com.trillplayer.tv

import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.media.session.MediaSession
import android.support.v4.media.session.MediaSessionCompat
import android.util.Log
import com.google.android.gms.cast.tv.CastReceiverContext
import com.google.android.gms.cast.tv.CastReceiverOptions
import com.google.android.gms.cast.tv.ReceiverOptionsProvider
import com.google.android.gms.tasks.Tasks
import com.trillplayer.android.TrillConnection
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject

private const val NAMESPACE = "urn:x-cast:com.trillplayer.slimproto"
private const val TAG = "TrillCast"

class TrillApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK) && getProcessName() == packageName) {
            runCatching { CastReceiverContext.initInstance(this) }
                .onFailure { Log.w(TAG, "Cast Connect unavailable", it) }
        }
    }
}

class TrillReceiverOptions : ReceiverOptionsProvider {
    override fun getOptions(context: Context): CastReceiverOptions {
        val connection = TrillConnection(context.applicationContext)
        return CastReceiverOptions.Builder(context)
            .setCastAppId("3D4475C9")
            .setStatusText("Trill")
            .setCustomNamespaces(listOf(NAMESPACE))
            .setLaunchRequestChecker { Tasks.forResult(connection.account != null) }
            .build()
    }
}

/** Cast wakes the app and identifies the transport. Audio always comes from
 * the paired server through RustLibrary. Never open a URL supplied by a sender. */
internal class TvCast(private val connection: TrillConnection, private val scope: CoroutineScope) {
    private var receiver: CastReceiverContext? = null
    private var reply: Job? = null

    fun start(session: MediaSession) {
        if (receiver != null) return
        runCatching {
            val cast = CastReceiverContext.getInstance()
            receiver = cast
            cast.mediaManager.setSessionCompatToken(MediaSessionCompat.Token.fromToken(session.sessionToken))
            cast.setMessageReceivedListener(NAMESPACE) { _, sender, data ->
                val query = runCatching { JSONObject(data) }.getOrNull()
                if (sender != null && query?.optString("type") == "IDENTIFY" && reply?.isActive != true) {
                    reply = scope.launch { identify(cast, sender, query) }
                }
            }
            cast.start()
            Log.i(TAG, "Receiver started")
        }.onFailure {
            Log.w(TAG, "Cannot start Cast Connect", it)
            stop()
        }
    }

    private suspend fun identify(cast: CastReceiverContext, sender: String, query: JSONObject) {
        val account = connection.account ?: return
        val nonce = query.optString("nonce")
        if (nonce.length != 32) return
        val uuid = withContext(Dispatchers.IO) {
            runCatching { connection.rpc(account, "", "serverstatus", 0, 0).optString("uuid") }.getOrNull()
        }
        if (receiver !== cast || connection.account != account || uuid.isNullOrBlank() || uuid != query.optString("server")) return
        val response = JSONObject().put("type", "PLAYER").put("nonce", nonce).put("player", connection.playerId)
        Log.i(TAG, "Replying to paired server")
        runCatching { cast.sendMessage(NAMESPACE, sender, response.toString()) }
            .onFailure { Log.w(TAG, "Cast sender disconnected", it) }
    }

    fun stop() {
        reply?.cancel()
        val cast = receiver ?: return
        receiver = null
        runCatching {
            cast.removeMessageReceivedListener(NAMESPACE)
            cast.mediaManager.setSessionCompatToken(null)
            cast.stop()
            Log.i(TAG, "Receiver stopped")
        }.onFailure { Log.w(TAG, "Cannot stop Cast Connect", it) }
    }
}
