package app.audioflow.deck

import android.app.Activity
import android.content.Intent
import android.os.Build
import android.util.Log

/**
 * Entry points between the Rust engine and the Android media service.
 *
 * Rust calls [onTransport] and [onNowPlaying]; the service calls [requestNowPlaying]
 * and [onMediaAction] back into Rust.
 */
object MediaBridge {
    private const val TAG = "AFMedia"
    private var activity: Activity? = null

    fun register(act: Activity) {
        activity = act
        registerBridge(this)
    }

    @JvmStatic external fun registerBridge(bridge: Any)
    @JvmStatic external fun onMediaAction(action: String)
    @JvmStatic external fun requestNowPlaying()

    /** Transport changed in the app UI (Rust already sent it to the engine). */
    @JvmStatic
    fun onTransport(action: String) {
        val ctx = activity ?: return
        Log.i(TAG, "ui transport: $action")
        val intent = Intent(ctx, PlaybackService::class.java).setAction("ui:$action")
        if (action == "play" && Build.VERSION.SDK_INT >= 26) {
            ctx.startForegroundService(intent)
        } else {
            ctx.startService(intent)
        }
    }

    /** Metadata pushed from Rust in reply to [requestNowPlaying]. */
    @JvmStatic
    fun onNowPlaying(json: String) {
        PlaybackService.onNowPlaying(json)
    }
}
