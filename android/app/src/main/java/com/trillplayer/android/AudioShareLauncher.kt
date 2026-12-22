package com.trillplayer.android

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Every share begins with a room choice and fresh system consent. The
 * projection grant never crosses the WebView bridge or survives a restart. */
internal class AudioShareLauncher(private val activity: ComponentActivity) {
    private data class Choice(val account: Account, val room: JSONObject)
    private var pending: Choice? = null
    private var chooser: AlertDialog? = null

    private fun message(text: String) = Toast.makeText(activity, text, Toast.LENGTH_LONG).show()

    private val projection = activity.registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val choice = pending
        pending = null
        val grant = result.data
        if (choice != null && result.resultCode == Activity.RESULT_OK && grant != null) {
            try {
                activity.startForegroundService(Intent(activity, AudioShareService::class.java)
                    .putExtra("grant", grant)
                    .putExtra("account", choice.account.key)
                    .putExtra("room", choice.room.toString()))
            } catch (_: Exception) {
                message("Couldn’t start sharing. Open Trill and try again.")
            }
        }
    }

    private fun requestProjection() {
        val manager = activity.getSystemService(MediaProjectionManager::class.java)
        try {
            projection.launch(manager.createScreenCaptureIntent())
        } catch (_: Exception) {
            pending = null
            message("Audio sharing isn’t available on this device")
        }
    }

    private val permissions = activity.registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        if (pending != null) {
            if (canCapture()) requestProjection() else {
                pending = null
                message("Android requires audio recording permission to share playback")
            }
        }
    }

    private fun canCapture() = activity.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

    suspend fun choose(api: TrillConnection, account: Account) {
        check(Build.VERSION.SDK_INT >= 29) { "Sharing requires Android 10 or later" }
        if (pending != null || chooser?.isShowing == true || AudioShareService.room != null) return
        val targets = withContext(Dispatchers.IO) { api.shareTargets(account).objects() }
        check(targets.isNotEmpty()) { "No other players available. Check player connections, groups and listening rules." }
        if (activity.isFinishing || activity.isDestroyed || api.account != account || chooser?.isShowing == true) return
        val header = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val inset = (24 * resources.displayMetrics.density).toInt()
            setPadding(inset, inset, inset, inset / 2)
            addView(TextView(context, null, android.R.attr.textAppearanceLarge).apply {
                text = "Share phone audio with…"
            })
            addView(TextView(context).apply {
                setPadding(0, inset / 3, 0, 0)
                text = "Android asks for recording and screen sharing permission. Trill sends the sound compatible apps are playing to your Trill server, which plays it on the player you choose. Your microphone and screen stay private."
            })
        }
        chooser = AlertDialog.Builder(activity)
            .setCustomTitle(header)
            .setItems(targets.map { it.getString("name") }.toTypedArray()) { _, i ->
                pending = Choice(account, targets[i])
                if (canCapture()) requestProjection() else {
                    val required = mutableListOf(Manifest.permission.RECORD_AUDIO)
                    if (Build.VERSION.SDK_INT >= 33) required += Manifest.permission.POST_NOTIFICATIONS
                    permissions.launch(required.toTypedArray())
                }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    fun stop() {
        pending = null
        chooser?.dismiss()
        activity.stopService(Intent(activity, AudioShareService::class.java))
    }
}
