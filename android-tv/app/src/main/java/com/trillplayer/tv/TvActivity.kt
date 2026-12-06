package com.trillplayer.tv

import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.res.ColorStateList
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.ClipDrawable
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.StateListDrawable
import android.media.AudioManager
import android.os.Bundle
import android.os.SystemClock
import android.speech.RecognizerIntent
import android.text.InputType
import android.text.TextUtils
import android.util.LruCache
import android.view.FocusFinder
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.doOnPreDraw
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import com.trillplayer.android.Account
import com.trillplayer.android.R
import com.trillplayer.android.TrillConnection
import kotlin.math.roundToInt

private const val BROWSE_PAGE = 100

class TvActivity : ComponentActivity() {
    private val navy = Color.rgb(16, 29, 42)
    private val panel = Color.rgb(28, 49, 65)
    private val ink = Color.rgb(220, 239, 248)
    private val gold = Color.rgb(255, 188, 37)
    private val muted = Color.rgb(164, 194, 210)
    private val regular by lazy { font(500) }
    private val strong by lazy { font(800) }
    private val wordmark by lazy { font(760) }
    private val buildTime by lazy {
        val stamp = assets.open("trill-build-time.txt").bufferedReader().use { Instant.parse(it.readText().trim()) }
        DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm:ss z", Locale.ROOT)
            .withZone(ZoneId.systemDefault()).format(stamp)
    }
    private lateinit var connection: TrillConnection
    private lateinit var stage: FrameLayout
    private lateinit var root: LinearLayout
    private var visualiser: TvVisualiser? = null
    private var visualOn = false
    private var lamp: ImageButton? = null
    private var lastKey = 0L
    private var swallowKeyUp = -1
    private lateinit var body: LinearLayout
    private lateinit var notice: TextView
    private var status: JSONObject? = null
    private var statusAt = 0L
    private val mediaPress = TvMediaPress()
    private var screen = Screen.PLAYER
    private var query = ""
    private var searchJob: Job? = null
    private var artJob: Job? = null
    private var artworkKey: String? = null
    private var lyricsRequest: List<String>? = null
    private var lyricsJob: Job? = null
    private var art: ImageView? = null
    private var title: TextView? = null
    private var subtitle: TvCreditsView? = null
    private var lyrics: TvLyricsView? = null
    private var playerPanel: FrameLayout? = null
    private var progressOverlay: LinearLayout? = null
    private var timeline: ProgressBar? = null
    private var times: TextView? = null
    private var toggle: ImageButton? = null
    private var pane: Pane? = null
    private val tabs = mutableMapOf<Pane, View>()
    private var browseJob: Job? = null
    private val browseStack = ArrayList<BrowseLevel>()
    private var djControl: Button? = null
    private var backThirty: Button? = null
    private var forwardThirty: Button? = null
    private val queueArtCache = LruCache<String, Bitmap>(48)
    private val queueArtSlots = Semaphore(3)
    private var queuePane: LinearLayout? = null
    private var queueResults: LinearLayout? = null
    private var queueStamp: String? = null
    private var queueLoadJob: Job? = null
    private var queueArtJob: Job? = null
    private var queueRows = emptyMap<Int, QueueRow>()
    private var queueCurrent = -1

    private data class QueueRow(
        val row: FrameLayout,
        val cover: ImageView,
        val fill: ClipDrawable,
        val marker: ImageView,
        val label: String,
        val artSource: String,
        val artKey: String,
    ) {
        fun mark(current: Boolean) {
            marker.alpha = if (current) 1f else 0f
            row.contentDescription = if (current) "$label, current track" else label
            if (!current) fill.level = 0
        }
    }

    private enum class Screen { PLAYER, AUDIO, SETUP }

    /** What the right-hand side of the player shows: it follows the focused control. */
    private enum class Pane { LYRICS, QUEUE, BROWSE, SEARCH, SETTINGS }

    /** One row of the player menus. With neither `open`, `run` nor `search`
     *  it's a heading, such as "Live stations". */
    private class BrowseItem(
        val label: String,
        val detail: String = "",
        val open: BrowseLevel? = null,
        val run: List<Any>? = null,
        val nowPlaying: Boolean = false,
        val search: Boolean = false,
    )

    /** A list in the player menus, loaded a page at a time. */
    private class BrowseLevel(val title: String, val load: suspend (offset: Int) -> Pair<List<BrowseItem>, Int>) {
        val items = ArrayList<BrowseItem>()
        var total = -1
        var focus = 0
    }

    private val voice = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val words = result.data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull()
        if (result.resultCode == RESULT_OK && !words.isNullOrBlank()) {
            query = words.trim()
            openSearch(autoRun = true)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        connection = TrillConnection(this)
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                when {
                    screen == Screen.PLAYER && pane == Pane.BROWSE && browseStack.size > 1 -> {
                        browseStack.removeAt(browseStack.lastIndex)
                        openBrowse(focusList = true)
                    }
                    screen == Screen.PLAYER && (pane != Pane.LYRICS || currentFocus !== toggle) -> backToLyrics()
                    screen == Screen.PLAYER || connection.account == null -> finish()
                    screen == Screen.AUDIO -> playerScreen(Pane.SETTINGS)
                    else -> playerScreen()
                }
            }
        })
        stage = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        setContentView(stage)
        if (connection.account == null) setupScreen() else playerScreen()
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                launch {
                    while (true) {
                        if (connection.account != null) updateStatus()
                        delay(if (screen == Screen.PLAYER) 900 else 3_000)
                    }
                }
                launch {
                    while (true) {
                        if (screen == Screen.PLAYER) {
                            paintPosition()
                            if (queuePane != null) paintQueue()
                        }
                        fadeOverVisualiser()
                        delay(100)
                    }
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        if (connection.account != null) {
            connectPlayer()
            switchOn()
        }
        if (visualOn) startVisualiser()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode == KeyEvent.KEYCODE_SEARCH && connection.account != null) {
            voiceSearch()
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onStop() {
        mediaPress.clear()
        releaseVisualiser()
        super.onStop()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        lastKey = SystemClock.uptimeMillis()
        if (event.action == KeyEvent.ACTION_UP && event.keyCode == swallowKeyUp) {
            swallowKeyUp = -1
            return true
        }
        // Over the visualiser, the first press only brings the player back.
        if (visualOn && root.alpha < 1f && TvMediaKey.from(event.keyCode) == null) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                root.animate().cancel()
                root.alpha = 1f
                swallowKeyUp = event.keyCode
            }
            return true
        }
        if (event.keyCode == KeyEvent.KEYCODE_DPAD_UP && leavePaneUpwards(event)) return true
        val media = TvMediaKey.from(event.keyCode)
        if (media == null || connection.account == null) return super.dispatchKeyEvent(event)
        mediaPress.dispatch(event, media, ::runMediaCommand)
        return true
    }

    /** Up from the top of a pane goes back to the control that opened it, not
     *  to whichever control happens to sit above, which would change the pane. */
    private fun leavePaneUpwards(event: KeyEvent): Boolean {
        val panel = playerPanel ?: return false
        val focused = currentFocus ?: return false
        if (screen != Screen.PLAYER || !focused.inside(panel)) return false
        val next = FocusFinder.getInstance().findNextFocus(root, focused, View.FOCUS_UP)
        if (next != null && next.inside(panel)) return false
        if (event.action == KeyEvent.ACTION_DOWN) (pane?.let(tabs::get) ?: toggle)?.requestFocus()
        return true
    }

    private fun View.inside(parent: View): Boolean {
        var view: View? = this
        while (view != null) {
            if (view === parent) return true
            view = view.parent as? View
        }
        return false
    }

    private fun backToLyrics() {
        if (screen != Screen.PLAYER) playerScreen()
        showPane(Pane.LYRICS)
        toggle?.requestFocus()
    }

    private fun toggleVisualiser() {
        visualOn = !visualOn
        if (visualOn) startVisualiser() else releaseVisualiser()
        lamp?.isActivated = visualOn
        lamp?.contentDescription = if (visualOn) "Visualiser on. Turn off" else "Visualiser off. Turn on"
        root.background = rootBackground()
        root.alpha = 1f
    }

    private fun startVisualiser() {
        if (visualiser != null) return
        visualiser = TvVisualiser(this).also { stage.addView(it, 0, FrameLayout.LayoutParams(-1, -1)) }
        lastKey = SystemClock.uptimeMillis()
    }

    private fun releaseVisualiser() {
        val view = visualiser ?: return
        visualiser = null
        view.release()
        stage.removeView(view)
        root.animate().cancel()
        root.alpha = 1f
    }

    /** With the visualiser on, the player fades away after a while without a key press. */
    private fun fadeOverVisualiser() {
        if (visualiser == null || root.alpha < 1f) return
        if (SystemClock.uptimeMillis() - lastKey > 10_000) root.animate().alpha(0f).setDuration(900).start()
    }

    private fun rootBackground() = if (visualOn) ColorDrawable(Color.argb(150, 10, 19, 29))
        else GradientDrawable(GradientDrawable.Orientation.TL_BR, intArrayOf(Color.rgb(21, 49, 69), navy, Color.rgb(10, 19, 29)))

    private fun runMediaCommand(media: TvMediaKey, delta: Double?) {
        act {
            ensurePlayer()
            if (delta == null) {
                send(*media.command)
            } else {
                val duration = status?.optDouble("duration", 0.0) ?: 0.0
                if (duration > 0) send("time", media.target(playbackPosition(status, duration), duration, delta))
            }
            updateStatus()
        }
    }

    private fun frame(destination: Screen, transport: View? = null) {
        screen = destination
        searchJob?.cancel()
        browseJob?.cancel()
        artJob?.cancel()
        lyricsJob?.cancel()
        clearQueuePane()
        artworkKey = null
        lyricsRequest = null
        art = null
        lyrics = null
        playerPanel = null
        pane = null
        tabs.clear()
        if (::root.isInitialized) stage.removeView(root)
        root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(48), dp(28), dp(48), dp(22))
            background = rootBackground()
        }
        val header = row()
        val logo = row().apply {
            contentDescription = "Trill"
            addView(ImageView(this@TvActivity).apply {
                setImageResource(R.drawable.trill_tv_wordmark_bird)
                (drawable as? BitmapDrawable)?.isFilterBitmap = true
                scaleType = ImageView.ScaleType.FIT_CENTER
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }, LinearLayout.LayoutParams(dp(49), dp(49)))
            addView(text("Trill", 38, ink).apply {
                typeface = wordmark
                letterSpacing = -.045f
                setSingleLine(true)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }, LinearLayout.LayoutParams(-2, -2).apply { leftMargin = dp(7) })
        }
        header.addView(logo, LinearLayout.LayoutParams(0, dp(54), 1f))
        if (connection.account != null && destination != Screen.SETUP) {
            if (destination == Screen.PLAYER) {
                transport?.let {
                    header.addView(it, LinearLayout.LayoutParams(-2, -2).apply { rightMargin = dp(14) })
                }
                val compact = resources.configuration.screenWidthDp < 850
                header spaced tab(Pane.QUEUE, button("Queue", compact = compact) { enterPane(Pane.QUEUE) })
                header spaced tab(Pane.BROWSE, button("Browse", compact = compact) { enterPane(Pane.BROWSE) })
                header spaced tab(Pane.SEARCH, iconButton("Search", R.drawable.trill_tv_search) { enterPane(Pane.SEARCH) })
                header spaced tab(Pane.SETTINGS, iconButton("Settings", R.drawable.trill_tv_settings) { enterPane(Pane.SETTINGS) })
            } else header spaced button("Now playing") { playerScreen() }
        }
        root.addView(header, LinearLayout.LayoutParams(-1, -2))
        body = column().apply { setPadding(0, dp(18), 0, 0) }
        root.addView(body, LinearLayout.LayoutParams(-1, 0, 1f))
        notice = text("", 17, muted).apply {
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            visibility = View.GONE
        }
        root.addView(notice, LinearLayout.LayoutParams(-1, -2))
        stage.addView(root, FrameLayout.LayoutParams(-1, -1))
    }

    private fun playerScreen(initial: Pane = Pane.LYRICS) {
        frame(Screen.PLAYER, playerTransport())
        val layout = row().apply { gravity = Gravity.TOP }
        body.addView(layout, LinearLayout.LayoutParams(-1, 0, 1f))
        val details = column()
        layout.addView(details, LinearLayout.LayoutParams(0, -1, .4f))
        val cover = FrameLayout(this).apply {
            background = surface(panel, 18)
            clipToOutline = true
        }
        art = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            contentDescription = "Artwork"
        }
        cover.addView(art, FrameLayout.LayoutParams(-1, -1))
        details.addView(cover, LinearLayout.LayoutParams(0, 0))
        val overlay = column().apply {
            setPadding(dp(18), dp(24), dp(18), dp(13))
            background = GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM,
                intArrayOf(Color.TRANSPARENT, Color.argb(230, 10, 19, 29)))
        }
        progressOverlay = overlay
        cover.addView(overlay, FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM))
        timeline = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 1_000
            progressTintList = ColorStateList.valueOf(gold)
            progressBackgroundTintList = ColorStateList.valueOf(Color.argb(115, 220, 239, 248))
            contentDescription = "Playback position"
        }
        times = text("", 16, ink).apply { gravity = Gravity.END }
        overlay.addView(times, LinearLayout.LayoutParams(-1, -2))
        overlay.addView(timeline, LinearLayout.LayoutParams(-1, dp(9)).apply { topMargin = dp(5) })

        val trackTitle = text("", 32, ink, true).apply {
            setSingleLine(true)
            ellipsize = TextUtils.TruncateAt.MARQUEE
            marqueeRepeatLimit = -1
            isSelected = true
        }
        val trackSubtitle = TvCreditsView(this, text("", 19, muted))
        title = trackTitle
        subtitle = trackSubtitle
        details.addView(trackTitle, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(12) })
        details.addView(trackSubtitle, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(4) })
        details.addOnLayoutChangeListener { view, _, _, _, _, _, _, _, _ ->
            val textWidth = View.MeasureSpec.makeMeasureSpec(view.width, View.MeasureSpec.EXACTLY)
            val textHeight = View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED)
            trackTitle.measure(textWidth, textHeight)
            trackSubtitle.measure(textWidth, textHeight)
            val available = (view.height - trackTitle.measuredHeight - trackSubtitle.measuredHeight - dp(16)).coerceAtLeast(0)
            val side = minOf(view.width, available, dp(560))
            val params = cover.layoutParams
            if (params.width != side) {
                params.width = side
                params.height = side
                cover.layoutParams = params
            }
        }

        val panel = FrameLayout(this)
        playerPanel = panel
        layout.addView(panel, LinearLayout.LayoutParams(0, -1, .6f).apply { leftMargin = dp(32) })
        lyrics = TvLyricsView(this, regular, ink, muted, gold).apply { visibility = View.GONE }

        paintPlayer()
        showPane(initial)
        when {
            initial != Pane.LYRICS -> tabs[initial]?.requestFocus()
            status == null || status!!.optInt("playlist_tracks", 0) > 0 -> toggle?.requestFocus()
            else -> tabs[Pane.SEARCH]?.requestFocus()
        }
    }

    /** A header control that shows its pane while it has focus. */
    private fun tab(which: Pane, view: View): View = view.apply {
        tabs[which] = this
        setOnFocusChangeListener { _, focused -> if (focused) showPane(which) }
    }

    /** Pressing a tab moves into its pane. */
    private fun enterPane(which: Pane) {
        showPane(which)
        val panel = playerPanel ?: return
        FocusFinder.getInstance().findNextFocus(root, tabs[which], View.FOCUS_DOWN)
            ?.takeIf { it.inside(panel) }?.requestFocus()
    }

    /** Before removing a focused view from the pane, give focus to the pane's
     *  tab: otherwise Android hands it to the first control, which shows the lyrics. */
    private fun holdFocus() {
        val panel = playerPanel ?: return
        if (currentFocus?.inside(panel) == true) pane?.let(tabs::get)?.requestFocus()
    }

    private fun showPane(which: Pane) {
        val panel = playerPanel ?: return
        if (pane == which) return
        if (pane == Pane.QUEUE) clearQueuePane()
        if (pane == Pane.SEARCH) searchJob?.cancel()
        if (pane == Pane.BROWSE) browseJob?.cancel()
        pane = which
        panel.removeAllViews()
        message("")
        when (which) {
            Pane.LYRICS -> {
                lyrics?.let { panel.addView(it, FrameLayout.LayoutParams(-1, -1)) }
                paintPosition()
            }
            Pane.QUEUE -> queuePane(panel)
            Pane.BROWSE -> browsePane(panel)
            Pane.SEARCH -> searchPane(panel)
            Pane.SETTINGS -> settingsPane(panel)
        }
    }

    private fun playerTransport(): LinearLayout {
        val transport = row().apply { gravity = Gravity.CENTER }
        lamp = transportButton("Visualiser off. Turn on", R.drawable.trill_tv_lava_lamp) { toggleVisualiser() }.apply {
            isActivated = visualOn
            if (visualOn) contentDescription = "Visualiser on. Turn off"
            imageTintList = ColorStateList(
                arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf(android.R.attr.state_activated), intArrayOf()),
                intArrayOf(navy, gold, ink),
            )
        }
        val previous = transportButton("Previous track", R.drawable.trill_tv_previous) { command("playlist", "index", "-1") }
        backThirty = button("−30s", compact = true) { seek(-30) }
        toggle = transportButton("Play", R.drawable.trill_tv_play, large = true) {
            when (status?.optString("mode")) {
                "play" -> command("pause", 1)
                "pause" -> command("pause", 0)
                else -> act { ensurePlayer(); send("play"); updateStatus() }
            }
        }
        forwardThirty = button("+30s", compact = true) { seek(30) }
        val next = transportButton("Next track", R.drawable.trill_tv_next) { command("playlist", "index", "+1") }
        for (control in listOf(checkNotNull(lamp), previous, checkNotNull(backThirty), checkNotNull(toggle), checkNotNull(forwardThirty), next)) {
            control.setOnFocusChangeListener { _, focused -> if (focused) showPane(Pane.LYRICS) }
            transport spaced control
        }
        return transport
    }

    private suspend fun updateStatus() {
        val reply = withContext(Dispatchers.IO) {
            val account = connection.account ?: return@withContext null
            runCatching { connection.rpc(account, connection.playerId, "status", "-", 1, "tags:aldy") }.getOrNull()
        } ?: return
        status = reply
        statusAt = SystemClock.elapsedRealtime()
        if (screen == Screen.PLAYER) {
            paintPlayer()
            if (queueStamp != null && reply.optString("playlist_timestamp") != queueStamp) loadQueuePane()
        }
    }

    private fun paintPlayer() {
        val status = status
        val track = status?.optJSONArray("playlist_loop")?.optJSONObject(0)
        val book = status?.optJSONObject("audiobook")
        val heading = book?.optString("title")?.takeIf(String::isNotBlank)
            ?: track?.optString("title") ?: "Nothing playing"
        if (title?.text?.contentEquals(heading) != true) title?.text = heading
        val artistName = book?.optString("author")?.takeIf(String::isNotBlank)
            ?: track?.optString("artist").orEmpty()
        val secondary = if (book != null) track?.optString("title").orEmpty() else track?.optString("album").orEmpty()
        val year = track?.optInt("year", 0)?.takeIf { it > 0 && book == null }?.toString().orEmpty()
        val credits = if (track == null) "Search your Trill library"
            else listOf(artistName, secondary, year).filter(String::isNotBlank).distinct().joinToString(" · ")
        subtitle?.show(credits)
        paintDj()
        val playing = status?.optString("mode") == "play"
        toggle?.setImageResource(if (playing) R.drawable.trill_tv_pause else R.drawable.trill_tv_play)
        toggle?.contentDescription = if (playing) "Pause" else "Play"
        val spoken = status?.has("audiobook") == true || track?.optString("url")?.startsWith("podcast:ep:") == true
        backThirty?.visibility = if (spoken) View.VISIBLE else View.GONE
        forwardThirty?.visibility = if (spoken) View.VISIBLE else View.GONE
        val id = track?.optLong("id", -1) ?: -1
        val songStart = track?.optLong("song_start_ms", 0) ?: 0
        val artist = track?.optString("artist").orEmpty()
        val song = track?.optString("title").orEmpty()
        loadLyrics(when {
            spoken -> null
            id >= 0 -> listOf("track_id:$id")
            songStart > 0 && artist.isNotBlank() && song.isNotBlank() -> listOf("artist:$artist", "title:$song")
            else -> null
        })
        paintPosition()
        val source = track?.optString("artwork_url").orEmpty().ifBlank {
            if (id >= 0) "/music/$id/cover_880x880_m.jpg" else ""
        }
        if (source == artworkKey) return
        artworkKey = source
        artJob?.cancel()
        val image = art ?: return
        image.scaleType = ImageView.ScaleType.CENTER_INSIDE
        image.setImageResource(R.drawable.trill_tv_wren)
        if (source.isBlank()) return
        artJob = lifecycleScope.launch {
            val thumbnail = withContext(Dispatchers.IO) {
                val account = connection.account ?: return@withContext null
                runCatching {
                    connection.playbackArtwork(account, source)?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
                        ?: connection.thumbnail(account, id)?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
                }.getOrNull()
            }
            if (thumbnail != null && artworkKey == source) {
                image.setImageBitmap(thumbnail)
                image.scaleType = ImageView.ScaleType.FIT_CENTER
            }
        }
    }

    private fun loadLyrics(request: List<String>?) {
        if (lyricsRequest == request) return
        lyricsRequest = request
        lyricsJob?.cancel()
        val view = lyrics ?: return
        view.message(if (request == null) null else "Loading lyrics…")
        if (request == null) return
        lyricsJob = lifecycleScope.launch {
            val data = withContext(Dispatchers.IO) {
                val account = connection.account ?: return@withContext null
                runCatching { connection.rpc(account, "", "lyrics", *request.toTypedArray()) }.getOrNull()
            }
            if (lyrics === view && lyricsRequest == request) {
                view.show(data)
                paintPosition()
            }
        }
    }

    private fun paintPosition() {
        val current = status
        val duration = current?.optDouble("duration", 0.0) ?: 0.0
        val position = playbackPosition(current, duration)
        progressOverlay?.visibility = if (duration > 0) View.VISIBLE else View.GONE
        if (duration > 0) {
            val preview = mediaPress.preview(SystemClock.uptimeMillis())
                ?.let { (position + it).coerceIn(0.0, (duration - 0.1).coerceAtLeast(0.0)) } ?: position
            timeline?.progress = (preview * 1000 / duration).toInt()
            val label = "${clock(preview)}  /  ${clock(duration)}"
            if (times?.text != label) times?.text = label
        }
        val songStart = current?.optJSONArray("playlist_loop")?.optJSONObject(0)?.optLong("song_start_ms", 0) ?: 0
        if (pane == Pane.LYRICS) {
            lyrics?.follow(if (songStart > 0) System.currentTimeMillis() - songStart else (position * 1000).toLong())
        }
    }

    private fun playbackPosition(current: JSONObject?, duration: Double): Double {
        val base = current?.optDouble("time", 0.0) ?: 0.0
        val running = current?.optString("mode") == "play" && current.optInt("player_connected") == 1
        val advance = if (running) (SystemClock.elapsedRealtime() - statusAt).coerceIn(0, 1_500) / 1000.0 else 0.0
        return (base + advance).coerceIn(0.0, if (duration > 0) duration else Double.MAX_VALUE)
    }

    private fun voiceSearch() {
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_PROMPT, "Search Trill")
        try {
            voice.launch(intent)
        } catch (_: ActivityNotFoundException) {
            openSearch()
            message("Voice search is unavailable on this device. Use the keyboard to search.")
        }
    }

    /** Show the search pane with the Search tab focused, searching for `query` straight away if asked. */
    private fun openSearch(autoRun: Boolean = false) {
        if (screen != Screen.PLAYER) playerScreen()
        tabs[Pane.SEARCH]?.requestFocus()
        val panel = playerPanel ?: return
        if (autoRun) {
            pane = null
            showPane(Pane.SEARCH)
            if (panel.childCount > 0) runSearch?.invoke()
        }
    }

    private var runSearch: (() -> Unit)? = null

    private fun searchPane(panel: FrameLayout) {
        val content = column()
        panel.addView(content, FrameLayout.LayoutParams(-1, -1))
        val controls = row()
        val input = field("Search music and audiobooks", query)
        controls.addView(input, LinearLayout.LayoutParams(0, dp(54), 1f))
        content.addView(controls)
        val results = list(content)
        fun search() {
            query = input.text.toString().trim()
            if (query.isEmpty()) return
            getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(input.windowToken, 0)
            searchJob?.cancel()
            results.removeAllViews()
            message("Searching…")
            searchJob = act {
                val sections = withContext(Dispatchers.IO) {
                    val account = requireNotNull(connection.account)
                    val term = "search:$query"
                    coroutineScope {
                        val tracks = async { connection.rpc(account, connection.playerId, "titles", 0, 20, term, "tags:ad") }
                        val albums = async { connection.rpc(account, connection.playerId, "albums", 0, 12, term, "tags:aj") }
                        val books = async { connection.rpc(account, connection.playerId, "albums", 0, 12, term, "tags:aj", "library_id:audiobooks") }
                        listOf(
                            Triple("Songs", "track_id", tracks.await().optJSONArray("titles_loop")),
                            Triple("Albums", "album_id", albums.await().optJSONArray("albums_loop")),
                            Triple("Audiobooks", "album_id", books.await().optJSONArray("albums_loop")),
                        )
                    }
                }
                var first: View? = null
                for ((label, tag, items) in sections) {
                    val rows = items.rows()
                    if (rows.isNotEmpty()) results.addView(text(label, 22, muted, true))
                    for (item in rows) {
                        val name = item.optString(if (tag == "track_id") "title" else "album")
                        val artist = item.optString("artist")
                        val id = item.optLong("id", -1)
                        val entry = listButton(name, artist) { play("playlistcontrol", "cmd:load", "$tag:$id") }
                        results.addView(entry, itemParams())
                        if (first == null) first = entry
                    }
                }
                message(if (first == null) "No matches for $query" else "")
                first?.requestFocus()
            }
        }
        runSearch = ::search
        input.imeOptions = EditorInfo.IME_ACTION_SEARCH
        input.setOnEditorActionListener { _, action, _ ->
            if (action != EditorInfo.IME_ACTION_SEARCH) false else { search(); true }
        }
        controls spaced button("Search") { search() }
        controls spaced button("Voice") { voiceSearch() }.apply { contentDescription = "Voice search" }
    }

    /** Start something from a pane, then go back to the lyrics. */
    private fun play(vararg command: Any) {
        act {
            ensurePlayer()
            send(*command)
            updateStatus()
            backToLyrics()
        }
    }

    private fun listButton(name: String, detail: String, action: () -> Unit) =
        button(listOf(name, detail).filter(String::isNotBlank).joinToString("  ·  "), action = action)
            .apply { gravity = Gravity.CENTER_VERTICAL or Gravity.START }

    /** Browse mirrors the menus Trill gives Squeezebox players (`menu`),
     *  starting in My Music: sub-menus by `node` and `weight`, and every list
     *  their actions lead to. Search has its own tab, so its item is left out. */
    private fun browseRoot() = BrowseLevel("My Music") {
        val all = send("menu", 0, 500, "direct:1").optJSONArray("item_loop").rows()
        lateinit var node: (String) -> List<BrowseItem>
        node = { id ->
            all.filter { it.optString("node") == id }
                .sortedBy { it.optDouble("weight", 100.0) }
                .map { menuItem(it, node) }
                .filterNot { it.search }
        }
        node("sqMusic").let { it to it.size }
    }

    private fun menuItem(item: JSONObject, node: ((String) -> List<BrowseItem>)? = null): BrowseItem {
        val lines = item.optString("text").split('\n').map(String::trim).filter(String::isNotEmpty)
        val label = lines.firstOrNull().orEmpty()
        val detail = lines.drop(1).joinToString(" · ")
        if (item.optInt("isANode") == 1 && node != null) {
            val id = item.optString("id")
            return BrowseItem(label, open = BrowseLevel(label) { node(id).let { it to it.size } })
        }
        if (item.has("input")) return BrowseItem(label, detail, search = true)
        val actions = item.optJSONObject("actions")
        val go = actions?.optJSONObject("go")
        val play = actions?.optJSONObject("play")
        return when {
            go != null && !go.has("nextWindow") -> BrowseItem(label, detail, open = BrowseLevel(label) { offset -> menuPage(go, offset) })
            go != null -> BrowseItem(label, detail, run = menuCommand(go), nowPlaying = go.optString("nextWindow") == "nowPlaying")
            play != null -> BrowseItem(label, detail, run = menuCommand(play), nowPlaying = true)
            else -> BrowseItem(label, detail)
        }
    }

    /** An action's command: its words, then its params as `name:value`. */
    private fun menuCommand(action: JSONObject, vararg range: Int): List<Any> {
        val words = action.optJSONArray("cmd")?.let { cmd -> (0 until cmd.length()).map { cmd.get(it) } }.orEmpty()
        val params = action.optJSONObject("params")?.let { p -> p.keys().asSequence().map { "$it:${p.get(it)}" }.toList() }.orEmpty()
        return words + range.toList() + params
    }

    private suspend fun menuPage(action: JSONObject, offset: Int): Pair<List<BrowseItem>, Int> {
        val reply = send(*menuCommand(action, offset, BROWSE_PAGE).toTypedArray())
        val items = reply.optJSONArray("item_loop").rows().map { menuItem(it) }
        return items to reply.optInt("count", offset + items.size)
    }

    private fun browsePane(panel: FrameLayout, focusList: Boolean = false) {
        if (browseStack.isEmpty()) browseStack += browseRoot()
        val level = browseStack.last()
        val content = column()
        panel.addView(content, FrameLayout.LayoutParams(-1, -1))
        val heading = row()
        heading.addView(text(browseStack.joinToString("  ›  ") { it.title }, 26, ink, true).apply { setSingleLine(true); ellipsize = TextUtils.TruncateAt.START },
            LinearLayout.LayoutParams(0, -2, 1f))
        content.addView(heading, LinearLayout.LayoutParams(-1, dp(52)))
        val results = list(content)
        lateinit var fill: (Int?) -> Unit

        fun loadMore(focusAt: Int?) {
            browseJob?.cancel()
            browseJob = act {
                val (items, total) = level.load(level.items.size)
                level.items += items
                level.total = if (items.isEmpty()) level.items.size else total
                if (pane == Pane.BROWSE && browseStack.lastOrNull() === level) fill(focusAt)
            }
        }

        fill = { focusAt ->
            results.removeAllViews()
            if (level.items.isEmpty()) results.addView(text("Nothing here", 22, muted))
            level.items.forEachIndexed { index, item ->
                val entry = if (item.open == null && item.run == null && !item.search) {
                    text(listOf(item.label, item.detail).filter(String::isNotBlank).joinToString("  ·  "), 21, muted, true)
                        .apply { setPadding(dp(4), dp(14), 0, dp(2)) }
                } else listButton(item.label, item.detail) {
                    level.focus = index
                    when {
                        item.search -> { tabs[Pane.SEARCH]?.requestFocus(); enterPane(Pane.SEARCH) }
                        item.open != null -> { browseStack += item.open; openBrowse(focusList = true) }
                        item.nowPlaying -> play(*checkNotNull(item.run).toTypedArray())
                        else -> act { ensurePlayer(); send(*checkNotNull(item.run).toTypedArray()); updateStatus() }
                    }
                }
                results.addView(entry, if (entry is Button) itemParams() else LinearLayout.LayoutParams(-1, -2))
                if (index == focusAt) entry.post { if (entry.isFocusable) entry.requestFocus() else entry.focusSearch(View.FOCUS_DOWN)?.requestFocus() }
            }
            val left = level.total - level.items.size
            if (left > 0) {
                val more = button("Show more · $left left") { holdFocus(); loadMore(level.items.size) }
                results.addView(more, itemParams())
            }
        }

        if (level.total < 0) {
            results.addView(text("Loading…", 22, muted))
            loadMore(if (focusList) 0 else null)
        } else fill(if (focusList) level.focus else null)
    }

    private fun openBrowse(focusList: Boolean) {
        val panel = playerPanel ?: return
        browseJob?.cancel()
        holdFocus()
        panel.removeAllViews()
        pane = Pane.BROWSE
        browsePane(panel, focusList)
    }

    private fun queuePane(panel: FrameLayout) {
        val pane = column()
        queuePane = pane
        panel.addView(pane, FrameLayout.LayoutParams(-1, -1))
        val tools = row().apply { gravity = Gravity.END or Gravity.CENTER_VERTICAL }
        val dj = button("DJ Off", compact = true) {
            val current = status ?: return@button
            val next = if (current.optString("playlist mode") == "on") "off" else "on"
            act { send("playlist", "mode", next); updateStatus() }
        }.apply { id = View.generateViewId() }
        djControl = dj
        tools.addView(dj, LinearLayout.LayoutParams(-2, dp(48)))
        pane.addView(tools, LinearLayout.LayoutParams(-1, -2))
        paintDj()
        queueResults = list(pane)
        loadQueuePane()
    }

    private fun loadQueuePane() {
        val pane = queuePane ?: return
        val results = queueResults ?: return
        val dj = djControl ?: return
        if (queueLoadJob?.isActive == true) return
        queueLoadJob = act {
            if (status == null) updateStatus()
            if (status == null) {
                results.removeAllViews()
                results.addView(text("Nothing queued", 24, muted))
                return@act
            }
            val current = status?.optInt("playlist_cur_index", 0) ?: 0
            val start = (current - 10).coerceAtLeast(0)
            val queue = send("status", start, 80, "tags:aldey")
            if (queuePane !== pane) return@act
            val firstLoad = queueStamp == null
            val scroller = results.parent as ScrollView
            val oldScroll = scroller.scrollY
            val focused = queueRows.entries.firstOrNull { it.value.row.hasFocus() }?.key
            queueArtJob?.cancel()
            scroller.setOnScrollChangeListener(null as View.OnScrollChangeListener?)
            holdFocus()
            results.removeAllViews()
            queueStamp = queue.optString("playlist_timestamp")
            queueCurrent = -1
            val entries = queue.optJSONArray("playlist_loop").rows()
            queueRows = entries.mapIndexed { index, item ->
                val position = item.optInt("playlist index", start + index)
                val entry = queueRow(item) {
                    act { ensurePlayer(); send("playlist", "index", position); updateStatus() }
                }
                results.addView(entry.row, LinearLayout.LayoutParams(-1, dp(68)).apply { topMargin = dp(7) })
                position to entry
            }.toMap()
            if (queueRows.isEmpty()) {
                results.addView(text("Nothing queued", 24, muted))
            } else {
                paintQueue()
                val initial = (queueRows[queueCurrent] ?: queueRows[current] ?: queueRows.values.first()).row
                scroller.doOnPreDraw {
                    if (queuePane === pane) {
                        val offset = if (firstLoad) (initial.top - scroller.height / 3).coerceAtLeast(0) else oldScroll
                        scroller.scrollTo(0, offset)
                        focused?.let { index -> (queueRows[index]?.row ?: initial).requestFocus() }
                        initial.id = View.generateViewId()
                        dj.nextFocusDownId = initial.id
                        loadQueueArt(scroller, queueRows.values)
                    }
                }
            }
        }
    }

    private fun paintDj() {
        val control = djControl ?: return
        val mode = status?.optString("playlist mode").orEmpty()
        val enabled = mode == "on"
        control.text = if (enabled) "DJ On" else "DJ Off"
        control.contentDescription = if (enabled) "DJ mode on. Turn off" else "DJ mode off. Turn on"
        control.isEnabled = mode == "on" || mode == "off"
    }

    private fun clearQueuePane() {
        queueLoadJob?.cancel()
        queueArtJob?.cancel()
        queuePane = null
        queueResults = null
        queueStamp = null
        djControl = null
        queueRows = emptyMap()
        queueCurrent = -1
    }

    private fun queueRow(item: JSONObject, action: () -> Unit): QueueRow {
        val title = item.optString("title")
        val artist = listOf(item.optString("artist"), item.optInt("year").takeIf { it > 0 }?.toString().orEmpty())
            .filter(String::isNotBlank).joinToString(" · ")
        val duration = item.optDouble("duration", 0.0).takeIf { it > 0 }?.let(::clock).orEmpty()
        val label = listOf(title, artist, duration).filter(String::isNotBlank).joinToString(", ")
        val fill = ClipDrawable(StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), ColorDrawable(Color.argb(50, 82, 52, 0)))
            addState(intArrayOf(), ColorDrawable(Color.argb(53, 255, 188, 37)))
        }, Gravity.START, ClipDrawable.HORIZONTAL)
        val row = FrameLayout(this).apply {
            background = focusSurface(primary = false)
            clipToOutline = true
            isFocusable = true
            defaultFocusHighlightEnabled = false
            setOnClickListener { action() }
        }
        row.addView(View(this).apply {
            background = fill
            isDuplicateParentStateEnabled = true
        }, FrameLayout.LayoutParams(-1, -1))
        val content = row().apply {
            isDuplicateParentStateEnabled = true
            setPadding(dp(9), 0, dp(14), 0)
        }
        val cover = ImageView(this).apply {
            setImageResource(R.drawable.trill_tv_wren)
            background = surface(navy, 5)
            clipToOutline = true
            scaleType = ImageView.ScaleType.FIT_CENTER
        }
        content.addView(cover, LinearLayout.LayoutParams(dp(53), dp(53)))
        val details = column().apply {
            isDuplicateParentStateEnabled = true
            setPadding(dp(14), 0, dp(14), 0)
        }
        details.addView(text(title, 21, ink, bold = true).queueText(ink))
        if (artist.isNotEmpty()) details.addView(text(artist, 16, muted).queueText(muted))
        content.addView(details, LinearLayout.LayoutParams(0, -2, 1f))
        content.addView(text(duration, 18, muted).queueText(muted).apply { gravity = Gravity.END },
            LinearLayout.LayoutParams(dp(76), -2))
        val marker = ImageView(this).apply {
            setImageResource(R.drawable.trill_tv_play)
            imageTintList = queueColors(gold)
            isDuplicateParentStateEnabled = true
            scaleType = ImageView.ScaleType.CENTER_INSIDE
            alpha = 0f
        }
        content.addView(marker, LinearLayout.LayoutParams(dp(23), dp(23)).apply { leftMargin = dp(12) })
        row.addView(content, FrameLayout.LayoutParams(-1, -1))
        val track = item.optLong("id", -1)
        val album = item.optLong("album_id", -1)
        val artSource = item.optString("artwork_url").ifBlank { if (track >= 0) "/music/$track/cover_144x144_m.jpg" else "" }
        val artKey = if (album >= 0) "album:$album" else artSource
        return QueueRow(row, cover, fill, marker, label, artSource, artKey).apply { mark(false) }
    }

    private fun TextView.queueText(color: Int): TextView = apply {
        isDuplicateParentStateEnabled = true
        setTextColor(queueColors(color))
        maxLines = 1
        ellipsize = TextUtils.TruncateAt.END
    }

    private fun queueColors(color: Int) = ColorStateList(
        arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf()), intArrayOf(navy, color),
    )

    private fun paintQueue() {
        val current = status ?: return
        val index = current.optInt("playlist_cur_index", -1)
        if (index != queueCurrent) {
            queueRows[queueCurrent]?.mark(false)
            queueRows[index]?.mark(true)
            queueCurrent = index
        }
        val duration = current.optDouble("duration", 0.0)
        queueRows[index]?.fill?.level =
            if (duration > 0) (playbackPosition(current, duration) / duration * 10_000).toInt() else 0
    }

    private fun loadQueueArt(scroller: ScrollView, rows: Collection<QueueRow>) {
        val account = connection.account ?: return
        val job = Job(lifecycleScope.coroutineContext[Job])
        queueArtJob = job
        val scope = CoroutineScope(lifecycleScope.coroutineContext + job)
        val requested = mutableSetOf<String>()
        val byArt = rows.groupBy { it.artKey }
        fun loadVisible() {
            if (!scroller.isAttachedToWindow || scroller.height == 0) return
            val top = scroller.scrollY - dp(76)
            val bottom = scroller.scrollY + scroller.height + dp(76)
            for (entry in rows) {
                if (entry.artSource.isBlank() || entry.row.bottom <= top || entry.row.top >= bottom) continue
                val key = "${account.server}/${entry.artKey}"
                val cached = queueArtCache.get(key)
                if (cached != null) {
                    entry.cover.setImageBitmap(cached)
                } else if (requested.add(key)) {
                    scope.launch {
                        val bitmap = queueArtSlots.withPermit {
                            withContext(Dispatchers.IO) {
                                runCatching {
                                    connection.playbackArtwork(account, entry.artSource)?.let {
                                        BitmapFactory.decodeByteArray(it, 0, it.size)
                                    }
                                }.getOrNull()
                            }
                        }
                        if (bitmap != null) {
                            queueArtCache.put(key, bitmap)
                            byArt[entry.artKey]?.forEach { it.cover.setImageBitmap(bitmap) }
                        }
                    }
                }
            }
        }
        scroller.setOnScrollChangeListener { _, _, _, _, _ -> loadVisible() }
        loadVisible()
    }

    private fun audioScreen() {
        frame(Screen.AUDIO)
        body.addView(text("Audio output", 36, ink, true))
        val results = list(body)
        val report = TvAudio.inspect(getSystemService(AudioManager::class.java), TvPlaybackService.audioDevice)
        results.addView(text(report.route, 27, gold, true))
        results.addView(text("Trill playback · Stereo PCM up to 48 kHz", 21, muted))
        speakerDelayControls(results)
        listOf("HDMI formats supported for direct playback" to report.direct,
            "Formats advertised by the output device" to report.advertised,
            "Other formats Android can decode" to report.decoded.filterNot(report.direct::contains)).forEach { (title, formats) ->
            if (formats.isNotEmpty()) {
                results.addView(text(title, 23, ink, true).apply { setPadding(0, dp(16), 0, 0) })
                results.addView(text(formats.joinToString("  ·  "), 20, muted))
            }
        }
        if (report.direct.isEmpty()) results.addView(text("Android reported no direct HDMI formats for this route.", 21, muted))
        results.addView(button("Refresh audio output") { audioScreen() }, itemParams())
    }

    private fun speakerDelayControls(parent: LinearLayout) {
        parent.addView(text("Speaker delay compensation", 23, ink, true).apply { setPadding(0, dp(16), 0, 0) })
        parent.addView(text("Increase this if the TV sounds late next to another player.", 19, muted))
        val controls = row().apply { setPadding(0, dp(9), 0, 0) }
        val value = text("—", 23, ink, true).apply { gravity = Gravity.CENTER }
        var delay: Int? = null
        lateinit var buttons: List<Button>
        fun showDelay(ms: Int) {
            delay = ms
            value.text = "$ms ms"
            buttons.forEach { it.isEnabled = true }
        }
        fun change(ms: Int?) {
            if (ms == null) return
            buttons.forEach { it.isEnabled = false }
            act {
                try {
                    showDelay(speakerDelay(ms.coerceIn(-2_000, 2_000)))
                } finally {
                    buttons.forEach { it.isEnabled = true }
                }
            }
        }
        val minus = button("−10 ms") { change(delay?.minus(10)) }
        val plus = button("+10 ms") { change(delay?.plus(10)) }
        val reset = button("Reset") { change(0) }
        buttons = listOf(minus, plus, reset)
        buttons.forEach { it.isEnabled = false }
        controls spaced minus
        controls.addView(value, LinearLayout.LayoutParams(dp(105), -2))
        controls spaced plus
        controls spaced reset
        parent.addView(controls)
        act { showDelay(speakerDelay()) }
    }

    private suspend fun speakerDelay(ms: Int? = null): Int = withContext(Dispatchers.IO) {
        val account = requireNotNull(connection.account)
        val path = "/api/players/${connection.playerId}/prefs"
        val request = ms?.let {
            JSONObject().put("sync_delay_ms", it).toString().toRequestBody("application/json".toMediaType())
        }
        connection.webRequest(account.server, path, if (request == null) "GET" else "PUT", request).use { response ->
            val data = JSONObject(response.body?.string().orEmpty())
            check(response.isSuccessful) { data.optString("error", "Couldn't load speaker delay") }
            ms ?: data.optInt("sync_delay_ms")
        }
    }

    private fun settingsPane(panel: FrameLayout) {
        val content = column()
        panel.addView(content, FrameLayout.LayoutParams(-1, -1))
        val account = connection.account
        content.addView(text(account?.server.orEmpty(), 24, muted))
        val who = text(if (account?.guest == true) "Not signed in" else "Signed in as ${account?.name.orEmpty()}", 21, ink)
            .apply { setPadding(0, dp(8), 0, 0) }
        content.addView(who)
        if (account?.guest == true) act {
            val rules = withContext(Dispatchers.IO) {
                runCatching {
                    connection.webRequest(account.server, "/api/state").use { response ->
                        JSONObject(response.body?.string().orEmpty()).optJSONObject("me")?.optString("restricted_to")
                    }
                }.getOrNull()
            }
            who.text = if (!rules.isNullOrEmpty() && rules != "null") "Not signed in · “$rules” parental rules apply"
                else "Not signed in · no parental rules on this TV (set them in Trill’s settings)"
        }
        content.addView(text("Build $buildTime", 19, muted).apply { setPadding(0, dp(4), 0, 0) })
        content.addView(text("MilkDrop visualisations by projectM (LGPL-2.1)", 19, muted).apply { setPadding(0, dp(4), 0, dp(8)) })
        content.addView(button("Audio output") { audioScreen() }, itemParams())
        content.addView(button(if (account?.guest == true) "Sign in or change server" else "Switch listener or server") { setupScreen() }, itemParams())
        if (account?.guest != true) content.addView(button("Sign out") {
            act {
                stopService(Intent(this, TvPlaybackService::class.java))
                withContext(Dispatchers.IO) { connection.logout() }
                status = null
                setupScreen()
            }
        }, itemParams())
    }

    private fun setupScreen() {
        frame(Screen.SETUP)
        body.addView(text("Connect to Trill", 39, ink, true))
        val controls = row()
        val address = field("Server address", connection.address.orEmpty()).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        }
        controls.addView(address, LinearLayout.LayoutParams(0, dp(54), 1f))
        body.addView(controls)
        val results = list(body)
        fun listeners() {
            act {
                val server = connection.verifyServer(address.text.toString())
                message("Connecting…")
                val people = withContext(Dispatchers.IO) { connection.people(server) }
                connection.rememberAddress(server)
                results.removeAllViews()
                results.addView(button("Use without signing in", primary = true) {
                    act {
                        val before = connection.account
                        val account = withContext(Dispatchers.IO) { connection.useWithoutSigningIn(server) }
                        if (before != account) stopService(Intent(this, TvPlaybackService::class.java))
                        status = null
                        connectPlayer()
                        playerScreen()
                    }
                }, itemParams())
                results.addView(text("This TV’s parental rules apply. Or sign in as an adult:", 19, muted).apply { setPadding(0, dp(4), 0, dp(8)) })
                results.addView(text(if (people.isEmpty()) "There are no adult listeners on this server." else "Choose a listener", 24, ink, true))
                val pin = field("PIN", "").apply {
                    inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD
                    visibility = View.GONE
                }
                var selected: JSONObject? = null
                val confirm = button("Sign in", primary = true) {
                    val person = selected ?: return@button
                    act {
                        val before = connection.account
                        val account = withContext(Dispatchers.IO) { connection.login(server, person.getLong("id"), pin.text.toString()) }
                        if (before != account) stopService(Intent(this, TvPlaybackService::class.java))
                        status = null
                        connectPlayer()
                        playerScreen()
                    }
                }.apply { visibility = View.GONE }
                for (person in people) {
                    results.addView(button(person.optString("name")) {
                        selected = person
                        val protected = person.optBoolean("has_pin")
                        pin.visibility = if (protected) View.VISIBLE else View.GONE
                        confirm.visibility = View.VISIBLE
                        (if (protected) pin else confirm).requestFocus()
                    }, itemParams())
                }
                results.addView(pin, itemParams())
                results.addView(confirm, itemParams())
                message("")
                results.getChildAt(0).requestFocus()
            }
        }
        fun discover() {
            act {
                results.removeAllViews()
                message("Looking for Trill on your network…")
                val servers = withContext(Dispatchers.IO) { connection.discoverServers() }
                for (server in servers.rows()) results.addView(button(server.optString("name")) {
                    address.setText(server.optString("address"))
                    listeners()
                }, itemParams())
                message(if (servers.length() > 0) "Choose your server" else "Enter your server address to connect.")
                results.getChildAt(0)?.requestFocus()
            }
        }
        controls spaced button("Connect", primary = true) { listeners() }
        val scan = button("Find servers") { discover() }
        controls spaced scan
        scan.requestFocus()
        if (address.text.isBlank()) discover()
    }

    private fun seek(delta: Int) = command("time", if (delta >= 0) "+$delta" else "$delta")

    private fun command(vararg command: Any) {
        act { send(*command); updateStatus() }
    }

    private suspend fun send(vararg command: Any): JSONObject = withContext(Dispatchers.IO) {
        val account: Account = connection.account ?: error("Sign in to Trill")
        connection.rpc(account, connection.playerId, *command)
    }

    /** The TV has no power button: opening the app means listening on it. */
    private fun switchOn() {
        lifecycleScope.launch {
            runCatching {
                repeat(24) {
                    val state = send("status", "-", 0)
                    if (state.optInt("player_connected") == 1) {
                        if (state.optInt("power", 1) == 0) send("power", 1)
                        return@launch
                    }
                    delay(250)
                }
            }
        }
    }

    private fun connectPlayer() {
        startForegroundService(Intent(this, TvPlaybackService::class.java))
    }

    private suspend fun ensurePlayer() {
        connectPlayer()
        repeat(24) {
            if (runCatching { send("status", "-", 0).optInt("player_connected") == 1 }.getOrDefault(false)) return
            delay(250)
        }
        error("This TV has not connected. Check the server address or approve the TV under Trill Settings.")
    }

    private fun act(work: suspend () -> Unit): Job = lifecycleScope.launch {
        try { work() } catch (error: Exception) {
            if (error is CancellationException) throw error
            message(error.message ?: "Couldn't reach Trill")
        }
    }

    private fun message(text: String) {
        notice.text = text
        notice.visibility = if (text.isBlank()) View.GONE else View.VISIBLE
    }

    private fun font(weight: Int): Typeface = Typeface.Builder(assets, "Nunito.ttf")
        .setFontVariationSettings("'wght' $weight").build() ?: Typeface.DEFAULT

    private fun text(value: String, size: Int, color: Int, bold: Boolean = false) = TextView(this).apply {
        text = value
        textSize = size.toFloat()
        setTextColor(color)
        typeface = if (bold) strong else regular
        includeFontPadding = false
    }

    private fun button(label: String, compact: Boolean = false, primary: Boolean = false, action: () -> Unit) =
        Button(this).apply {
            text = label
            textSize = if (compact) 17f else 20f
            typeface = strong
            setAllCaps(false)
            setPadding(dp(if (compact) 9 else 17), 0, dp(if (compact) 9 else 17), 0)
            minWidth = dp(if (compact) 46 else 88)
            minimumWidth = minWidth
            minHeight = dp(52)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            background = focusSurface(primary)
            defaultFocusHighlightEnabled = false
            setTextColor(if (primary) ColorStateList.valueOf(navy) else ColorStateList(
                arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf()), intArrayOf(navy, ink),
            ))
            setOnClickListener { action() }
        }

    private fun transportButton(label: String, icon: Int, large: Boolean = false, action: () -> Unit) =
        ImageButton(this).apply {
            setImageResource(icon)
            contentDescription = label
            val compact = resources.configuration.screenWidthDp < 850
            val width = if (large) (if (compact) 53 else 64) else (if (compact) 42 else 48)
            layoutParams = LinearLayout.LayoutParams(dp(width), dp(if (large) 54 else 46))
            background = focusSurface(primary = false)
            defaultFocusHighlightEnabled = false
            imageTintList = ColorStateList(arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf()),
                intArrayOf(navy, ink))
            setOnClickListener { action() }
        }

    private fun iconButton(label: String, icon: Int, action: () -> Unit) =
        transportButton(label, icon, action = action).apply { layoutParams = LinearLayout.LayoutParams(dp(54), dp(52)) }

    private fun field(hint: String, value: String) = EditText(this).apply {
        this.hint = hint
        setText(value)
        setTextColor(ink)
        setHintTextColor(muted)
        setSingleLine(true)
        textSize = 21f
        typeface = regular
        setPadding(dp(15), 0, dp(15), 0)
        background = StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), surface(panel, 11, gold))
            addState(intArrayOf(), surface(panel, 11))
        }
    }

    private fun focusSurface(primary: Boolean): StateListDrawable = StateListDrawable().apply {
        addState(intArrayOf(android.R.attr.state_focused), surface(if (primary) ink else gold, 11))
        addState(intArrayOf(), surface(if (primary) gold else panel, 11))
    }

    private fun surface(color: Int, radius: Int, border: Int? = null) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radius).toFloat()
        border?.let { setStroke(dp(2), it) }
    }

    private fun list(parent: LinearLayout): LinearLayout {
        val items = column().apply { setPadding(0, dp(14), dp(8), dp(8)) }
        val scroll = ScrollView(this).apply { isFillViewport = true; addView(items) }
        parent.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        return items
    }

    private fun column() = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    private fun row() = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
    private fun itemParams() = LinearLayout.LayoutParams(-1, dp(55)).apply { topMargin = dp(7) }
    private infix fun LinearLayout.spaced(view: View) {
        val params = (view.layoutParams as? LinearLayout.LayoutParams)
            ?: LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, dp(52))
        params.leftMargin = dp(9)
        addView(view, params)
    }
    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()
    private fun JSONArray?.rows() = (0 until (this?.length() ?: 0)).mapNotNull { this?.optJSONObject(it) }

    private fun clock(seconds: Double): String {
        val duration = seconds.toLong().coerceAtLeast(0)
        val hours = duration / 3600
        return if (hours > 0) String.format(Locale.ROOT, "%d:%02d:%02d", hours, duration / 60 % 60, duration % 60)
        else String.format(Locale.ROOT, "%d:%02d", duration / 60, duration % 60)
    }
}
