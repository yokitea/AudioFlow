package app.audioflow.deck

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.util.Base64
import android.util.Log
import org.json.JSONObject

/**
 * Keeps the process alive while the engine thread plays, and mirrors the deck
 * into a MediaSession + notification. Rust owns the Player; this service owns
 * the Android lifecycle and forwards transport both ways.
 */
class PlaybackService : Service() {
    companion object {
        private const val TAG = "AFMedia"
        private const val CHANNEL = "playback"
        private const val NOTIF_ID = 41

        @Volatile private var instance: PlaybackService? = null

        fun onNowPlaying(json: String) {
            instance?.postNowPlaying(json)
        }
    }

    private lateinit var session: MediaSession
    private lateinit var audioManager: AudioManager
    private lateinit var notifier: NotificationManager
    private val handler = Handler(Looper.getMainLooper())
    // The metadata poll crosses JNI (and the first cover read walks SAF), so it
    // must never run on the main thread: that was an ANR waiting to happen.
    private val pollThread = HandlerThread("af-media-poll").apply { start() }
    private val pollHandler = Handler(pollThread.looper)
    private var focusRequest: AudioFocusRequest? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var playing = false
    private var paused = false
    private var title = ""
    private var artist = ""
    private var album = ""
    private var coverKey = ""
    private var cover: Bitmap? = null
    private var positionMs = 0L
    private var durationMs = 0L

    private val poller = object : Runnable {
        override fun run() {
            MediaBridge.requestNowPlaying()
            pollHandler.postDelayed(this, 1000)
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        audioManager = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        notifier = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        session = MediaSession(this, "AudioFlow")
        session.setCallback(object : MediaSession.Callback() {
            override fun onPlay() { MediaBridge.onMediaAction("play") }
            override fun onPause() { MediaBridge.onMediaAction("pause") }
            override fun onSkipToNext() { MediaBridge.onMediaAction("next") }
            override fun onSkipToPrevious() { MediaBridge.onMediaAction("prev") }
            override fun onStop() { MediaBridge.onMediaAction("stop") }
        })
        session.isActive = true
        createChannel()
        Log.i(TAG, "service created")
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val action = intent?.action ?: "ui:play"
        Log.i(TAG, "onStartCommand: $action")
        when {
            action == "ui:stop" || action == "media:stop" -> {
                if (action.startsWith("media:")) MediaBridge.onMediaAction("stop")
                stopSelf()
                return START_NOT_STICKY
            }
            action.startsWith("media:") -> {
                MediaBridge.onMediaAction(action.removePrefix("media:"))
            }
        }
        startForeground(NOTIF_ID, buildNotification())
        requestFocus()
        pollHandler.removeCallbacks(poller)
        pollHandler.post(poller)
        // The engine thread lives in this process; a restarted service without it
        // could only show a dead notification.
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        Log.i(TAG, "service destroyed")
        pollHandler.removeCallbacks(poller)
        pollThread.quitSafely()
        session.isActive = false
        session.release()
        abandonFocus()
        releaseWake()
        instance = null
        super.onDestroy()
    }

    private fun postNowPlaying(json: String) {
        handler.post { applyNowPlaying(json) }
    }

    private fun applyNowPlaying(json: String) {
        val o = try { JSONObject(json) } catch (e: Exception) { return }
        title = o.optString("title")
        artist = o.optString("artist")
        album = o.optString("album")
        playing = o.optBoolean("playing")
        paused = o.optBoolean("paused")
        durationMs = (o.optDouble("lengthSecs", 0.0) * 1000).toLong()
        positionMs = (o.optDouble("positionSecs", 0.0) * 1000).toLong()

        val key = album + "|" + title
        if (key != coverKey) {
            coverKey = key
            cover = decodeCover(o.optString("cover", ""))
        }

        val md = MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_TITLE, title)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, artist)
            .putString(MediaMetadata.METADATA_KEY_ALBUM, album)
            .putLong(MediaMetadata.METADATA_KEY_DURATION, durationMs)
            .apply { cover?.let { putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, it) } }
            .build()
        session.setMetadata(md)

        val actions = PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or
            PlaybackState.ACTION_PLAY_PAUSE or PlaybackState.ACTION_SKIP_TO_NEXT or
            PlaybackState.ACTION_SKIP_TO_PREVIOUS or PlaybackState.ACTION_STOP
        val state = when {
            playing -> PlaybackState.STATE_PLAYING
            paused -> PlaybackState.STATE_PAUSED
            else -> PlaybackState.STATE_STOPPED
        }
        session.setPlaybackState(
            PlaybackState.Builder()
                .setActions(actions)
                .setState(state, positionMs, if (playing) 1f else 0f)
                .build()
        )
        notifier.notify(NOTIF_ID, buildNotification())

        if (playing) acquireWake() else releaseWake()
    }

    private fun decodeCover(dataUrl: String): Bitmap? {
        if (!dataUrl.startsWith("data:")) return null
        val b64 = dataUrl.substringAfter(',', "")
        if (b64.isEmpty()) return null
        return try {
            val bytes = Base64.decode(b64, Base64.DEFAULT)
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            var sample = 1
            while (bounds.outWidth / (sample * 2) >= 512) sample *= 2
            val opts = BitmapFactory.Options().apply { inSampleSize = sample }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
        } catch (e: Exception) {
            Log.w(TAG, "cover decode failed: ${e.message}")
            null
        }
    }

    private fun actionIntent(action: String, code: Int): PendingIntent {
        val i = Intent(this, PlaybackService::class.java).setAction("media:$action")
        return PendingIntent.getService(
            this,
            code,
            i,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun buildNotification(): Notification {
        val content = PendingIntent.getActivity(
            this,
            7,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val toggle = if (playing) actionIntent("pause", 1) else actionIntent("play", 1)
        val toggleTitle = if (playing) "Pause" else "Play"

        val builder = Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_media_play)
            .setContentTitle(title.ifEmpty { "AudioFlow" })
            .setContentText(listOf(artist, album).filter { it.isNotEmpty() }.joinToString(" · "))
            .setContentIntent(content)
            .setOngoing(playing)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .addAction(Notification.Action.Builder(null, "Prev", actionIntent("prev", 2)).build())
            .addAction(Notification.Action.Builder(null, toggleTitle, toggle).build())
            .addAction(Notification.Action.Builder(null, "Next", actionIntent("next", 3)).build())
            .setStyle(
                Notification.MediaStyle()
                    .setMediaSession(session.sessionToken)
                    .setShowActionsInCompactView(0, 1, 2)
            )
        cover?.let { builder.setLargeIcon(it) }
        return builder.build()
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT < 26) return
        val ch = NotificationChannel(CHANNEL, "Playback", NotificationManager.IMPORTANCE_LOW)
        ch.setShowBadge(false)
        notifier.createNotificationChannel(ch)
    }

    private fun requestFocus() {
        if (focusRequest != null) return
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attrs)
            .setOnAudioFocusChangeListener { change ->
                Log.i(TAG, "focus change: $change")
                if (change <= AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
                    MediaBridge.onMediaAction("pause")
                }
                // Policy: do not auto-resume on gain; the deck stays paused until
                // the listener presses play.
            }
            .build()
        focusRequest = req
        audioManager.requestAudioFocus(req)
    }

    private fun abandonFocus() {
        focusRequest?.let { audioManager.abandonAudioFocusRequest(it) }
        focusRequest = null
    }

    private fun acquireWake() {
        if (wakeLock?.isHeld == true) return
        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "AudioFlow:playback").apply {
            setReferenceCounted(false)
            acquire(10 * 60 * 1000L)
        }
    }

    private fun releaseWake() {
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
    }
}
