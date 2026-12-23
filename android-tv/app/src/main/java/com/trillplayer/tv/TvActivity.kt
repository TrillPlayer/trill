package com.trillplayer.tv

import android.app.Dialog
import android.net.Uri
import java.io.IOException
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.res.ColorStateList
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.ClipDrawable
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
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
import android.view.WindowManager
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
/** How long up or down is held before a long list moves a letter at a time, and how often it moves. */
private const val HOLD_MS = 1_200L
private const val STEP_MS = 350L

class TvActivity : ComponentActivity() {
    private val black = Color.rgb(17, 19, 18)
    private val panel = Color.rgb(38, 43, 40)
    private val ink = Color.rgb(243, 246, 244)
    private val muted = Color.rgb(192, 199, 195)
    /** The control the remote is on. */
    private val signal = Color.rgb(200, 30, 14)
    /** What's playing: the position, the line being sung, the row in the queue. */
    private val phosphor = Color.rgb(124, 255, 230)
    private val regular by lazy { font("Medium") }
    private val lyricFace by lazy { font("SemiBold") }
    private val strong by lazy { font("Bold") }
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
    private var albumGrid: TvAlbumGrid? = null
    private var albumGridButton: View? = null
    private var albumGridDetails: BrowseLevel? = null
    private var transferringGridFocus = false
    private val gridMediaPlay: () -> Boolean = ::playGridAlbum
    private var browsePopularityJob: Job? = null
    private val albumPopularity = LruCache<Long, Map<String, Int>>(24)
    private val browseStack = ArrayList<BrowseLevel>()
    private var djControl: Button? = null
    private var babyControl: Button? = null
    private var babyModeJob: Job? = null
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
    private var browseArtJob: Job? = null
    /** The list row the play key went down on, until it comes up. */
    private var playKeyRow: View? = null
    private lateinit var nowOverlay: LinearLayout
    private lateinit var visualLyrics: VisualLyricsView
    private lateinit var nowYear: TextView
    private var nowCardArt: ImageView? = null
    private var nowCardTitle: TextView? = null
    private var nowCardArtist: TextView? = null

    /** What a list row can do besides opening: play it now, next, or last. */
    private class RowActions(val title: String, val play: List<Any>?, val next: List<Any>?, val add: List<Any>?, val open: (() -> Unit)?)

    /** One picture in a list, loaded when it scrolls into view. */
    private class ArtSlot(val view: View, val source: String, val key: String, val show: (Bitmap) -> Unit)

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
            row.isActivated = current
            row.contentDescription = if (current) "$label, current track" else label
            if (!current) fill.level = 0
        }
    }

    private enum class Screen { PLAYER, AUDIO, SETUP }

    /** What the right-hand side of the player shows: it follows the focused control. */
    private enum class Pane { LYRICS, QUEUE, BROWSE, SEARCH, SETTINGS }

    /** One row of the player menus. With neither `open`, `run` nor `search`
     *  it's a heading, such as "Live stations". */
    private data class BrowseItem(
        val label: String,
        val detail: String = "",
        val open: BrowseLevel? = null,
        val run: List<Any>? = null,
        val nowPlaying: Boolean = false,
        val search: Boolean = false,
        val play: List<Any>? = null,
        val next: List<Any>? = null,
        val add: List<Any>? = null,
        val icon: String = "",
        /** What the server sorts it by, when it says. */
        val key: String = "",
        /** Something to do that isn't a player command, like starting a tour. */
        val action: (() -> Unit)? = null,
        val localIcon: Int = 0,
        val randomAlbums: Boolean = false,
        val trackId: String? = null,
    )

    /** A list in the player menus, loaded a page at a time. */
    private class BrowseLevel(val title: String, val albumId: Long? = null, val load: suspend (offset: Int) -> Pair<List<BrowseItem>, Int>) {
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
                    albumGrid?.visibility == View.VISIBLE -> closeAlbumGrid(restoreFocus = true)
                    pane == Pane.BROWSE && albumGridDetails != null && browseStack.lastOrNull() === albumGridDetails -> {
                        browseStack.removeAt(browseStack.lastIndex)
                        albumGridDetails = null
                        openBrowse(focusList = false)
                        showAlbumGrid()
                    }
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
        createNowOverlay()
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

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.action == "com.google.android.gms.cast.tv.action.LAUNCH" && connection.account != null) {
            connectPlayer()
            if (screen == Screen.PLAYER) backToLyrics() else playerScreen()
        }
    }

    override fun onStart() {
        super.onStart()
        TvPlaybackService.setVisible(true)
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

    override fun onResume() {
        super.onResume()
        TvPlaybackService.playFocusedAlbum = gridMediaPlay
    }

    override fun onPause() {
        if (TvPlaybackService.playFocusedAlbum === gridMediaPlay) TvPlaybackService.playFocusedAlbum = null
        super.onPause()
    }

    override fun onStop() {
        TvPlaybackService.setVisible(false)
        mediaPress.clear()
        releaseVisualiser()
        super.onStop()
    }

    // Activity.dispatchKeyEvent is the public framework callback. AndroidX lint
    // resolves it through the restricted core superclass of ComponentActivity.
    @android.annotation.SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        lastKey = SystemClock.uptimeMillis()
        if (event.action == KeyEvent.ACTION_UP && event.keyCode == swallowKeyUp) {
            swallowKeyUp = -1
            return true
        }
        albumGrid?.takeIf { it.visibility == View.VISIBLE }?.let { grid ->
            if (TvMediaKey.playsSelection(event.keyCode)) {
                if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                    swallowKeyUp = event.keyCode
                    playGridAlbum()
                }
                return true
            }
            if (grid.key(event)) return true
        }
        // Over the visualiser, the first press only brings the player back.
        if (visualOn && root.alpha < 1f && TvMediaKey.from(event.keyCode) == null) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                root.animate().cancel()
                root.alpha = 1f
                showNowOverlay(false)
                swallowKeyUp = event.keyCode
            }
            return true
        }
        if (pane == Pane.BROWSE && letterJump?.key(event) == true) return true
        if (event.keyCode == KeyEvent.KEYCODE_DPAD_UP && leavePaneUpwards(event)) return true
        val media = TvMediaKey.from(event.keyCode)
        if (media == TvMediaKey.TOGGLE && playOnRow(event)) return true
        if (media == null || connection.account == null) return super.dispatchKeyEvent(event)
        mediaPress.dispatch(event, media, ::runMediaCommand)
        return true
    }

    /** On a list row, the play key plays that row; held, it offers the choices. */
    private fun playOnRow(event: KeyEvent): Boolean {
        val focused = currentFocus
        val actions = focused?.tag as? RowActions
        when (event.action) {
            KeyEvent.ACTION_DOWN -> {
                if (event.repeatCount == 0) {
                    if (actions?.play == null) return false
                    playKeyRow = focused
                    return true
                }
                if (playKeyRow == null) return actions?.play != null
                if (playKeyRow === focused && event.eventTime - event.downTime >= 500) {
                    playKeyRow = null
                    actions?.let(::showRowOptions)
                }
                return true
            }
            KeyEvent.ACTION_UP -> {
                val row = playKeyRow ?: return false
                playKeyRow = null
                val play = (row.tag as? RowActions)?.play
                if (!event.isCanceled && play != null) play(*play.toTypedArray())
                return true
            }
        }
        return false
    }

    /** Play now, play next, add to the queue, or open. */
    private fun showRowOptions(actions: RowActions) {
        val dialog = Dialog(this)
        val box = column().apply {
            setPadding(dp(26), dp(22), dp(26), dp(20))
            background = surface(black, 8, panel)
        }
        box.contentDescription = actions.title
        val options = ArrayList<View>()
        fun option(label: String, run: () -> Unit) {
            val entry = button(label) { dialog.dismiss(); run() }.apply {
                gravity = Gravity.CENTER_VERTICAL or Gravity.START
                id = View.generateViewId()
            }
            box.addView(entry, itemParams().apply { if (options.isEmpty()) topMargin = 0 })
            options += entry
        }
        actions.play?.let { command -> option("Play now") { play(*command.toTypedArray()) } }
        actions.next?.let { command -> option("Play next") { queueUp(command, "Playing next: ${actions.title}") } }
        actions.add?.let { command -> option("Add to queue") { queueUp(command, "Added to the queue: ${actions.title}") } }
        actions.open?.let { open -> option("Open") { open() } }
        option("Cancel") {}
        // Up from the top goes round to Cancel, and down from Cancel to the top.
        options.first().nextFocusUpId = options.last().id
        options.last().nextFocusDownId = options.first().id
        dialog.setContentView(box, ViewGroup.LayoutParams(dp(520), -2))
        dialog.window?.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
        dialog.show()
    }

    private fun queueUp(command: List<Any>, done: String) {
        act {
            ensurePlayer()
            send(*command.toTypedArray())
            updateStatus()
            message(done)
            delay(4_000)
            if (notice.text == done) message("")
        }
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
        closeAlbumGrid()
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
        showNowOverlay(false)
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
        showNowOverlay(false)
    }

    /** With the visualiser on, the player fades away after a while without a key press. */
    private fun fadeOverVisualiser() {
        if (visualiser == null || root.alpha < 1f || albumGrid?.visibility == View.VISIBLE) return
        if (SystemClock.uptimeMillis() - lastKey > 10_000) {
            root.animate().alpha(0f).setDuration(900).start()
            showNowOverlay(true)
        }
    }

    private fun rootBackground() = ColorDrawable(if (visualOn) Color.argb(150, 10, 13, 12) else black)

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
        closeAlbumGrid()
        browsePopularityJob?.cancel()
        screen = destination
        searchJob?.cancel()
        browseJob?.cancel()
        browseArtJob?.cancel()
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
                // A big picture drawn small: without this its edges come out ragged.
                (drawable as? BitmapDrawable)?.setMipMap(true)
                imageTintList = ColorStateList.valueOf(ink)
                scaleType = ImageView.ScaleType.FIT_CENTER
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }, LinearLayout.LayoutParams(dp(49), dp(49)))
            addView(text("Trill", 39, ink, true).apply {
                letterSpacing = -.03f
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
        nowOverlay.bringToFront()
    }

    private fun createNowOverlay() {
        nowOverlay = column().apply {
            visibility = View.INVISIBLE
            setPadding(dp(24), dp(14), dp(24), dp(20))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        }
        stage.addView(nowOverlay, FrameLayout.LayoutParams(-1, -1))
        visualLyrics = VisualLyricsView(this, strong, ink, phosphor)
        nowOverlay.addView(visualLyrics, LinearLayout.LayoutParams(-1, 0, 1f).apply { bottomMargin = dp(12) })
        val card = row().apply {
            setPadding(dp(12), dp(12), dp(20), dp(12))
            background = surface(Color.argb(170, 10, 13, 12), 8)
        }
        val cover = ImageView(this).apply {
            setImageResource(R.drawable.trill_tv_wren)
            setBackgroundColor(black)
            scaleType = ImageView.ScaleType.CENTER_CROP
        }
        val words = column().apply { setPadding(dp(18), 0, 0, 0) }
        val heading = text("", 28, ink, true).apply { setSingleLine(true); ellipsize = TextUtils.TruncateAt.END }
        val credits = text("", 20, muted).apply { setSingleLine(true); ellipsize = TextUtils.TruncateAt.END }
        words.addView(heading, LinearLayout.LayoutParams(-2, -2))
        nowYear = text("", 20, muted)
        val details = row().apply {
            addView(credits, LinearLayout.LayoutParams(-2, -2, 1f))
            addView(nowYear)
        }
        words.addView(details, LinearLayout.LayoutParams(-2, -2).apply { topMargin = dp(4) })
        val side = heading.lineHeight + credits.lineHeight + dp(4)
        card.addView(cover, LinearLayout.LayoutParams(side, side))
        card.addView(words, LinearLayout.LayoutParams(-2, -2))
        nowOverlay.addView(card, LinearLayout.LayoutParams(-2, -2))
        heading.maxWidth = dp(620)
        credits.maxWidth = dp(540)
        nowCardArt = cover
        nowCardTitle = heading
        nowCardArtist = credits
    }

    private fun showNowOverlay(visible: Boolean) {
        nowOverlay.animate().cancel()
        nowOverlay.visibility = if (visible) View.VISIBLE else View.INVISIBLE
        if (visible) {
            paintPosition()
            nowOverlay.alpha = 0f
            nowOverlay.animate().alpha(1f).setDuration(900).start()
        }
    }

    private fun playerScreen(initial: Pane = Pane.LYRICS) {
        frame(Screen.PLAYER, playerTransport())
        val layout = row().apply { gravity = Gravity.TOP }
        body.addView(layout, LinearLayout.LayoutParams(-1, 0, 1f))
        val details = column()
        layout.addView(details, LinearLayout.LayoutParams(0, -1))
        val cover = FrameLayout(this).apply { setBackgroundColor(panel) }
        art = ImageView(this).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            contentDescription = "Artwork"
        }
        cover.addView(art, FrameLayout.LayoutParams(-1, -1))
        details.addView(cover, LinearLayout.LayoutParams(0, 0))
        val overlay = column().apply {
            setPadding(dp(18), dp(24), dp(18), dp(13))
            background = GradientDrawable(GradientDrawable.Orientation.TOP_BOTTOM,
                intArrayOf(Color.TRANSPARENT, Color.argb(235, 5, 10, 9)))
        }
        progressOverlay = overlay
        cover.addView(overlay, FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM))
        timeline = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 1_000
            progressTintList = ColorStateList.valueOf(phosphor)
            progressBackgroundTintList = ColorStateList.valueOf(Color.argb(71, 255, 255, 255))
            contentDescription = "Playback position"
        }
        times = text("", 18, ink).apply { gravity = Gravity.END }
        overlay.addView(times, LinearLayout.LayoutParams(-1, -2))
        overlay.addView(timeline, LinearLayout.LayoutParams(-1, dp(9)).apply { topMargin = dp(5) })

        val trackTitle = text("", 32, ink, true).apply {
            setSingleLine(true)
            ellipsize = TextUtils.TruncateAt.MARQUEE
            marqueeRepeatLimit = -1
            isSelected = true
        }
        val trackSubtitle = TvCreditsView(this, text("", 20, muted))
        title = trackTitle
        subtitle = trackSubtitle
        details.addView(trackTitle, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(12) })
        details.addView(trackSubtitle, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(4) })
        // One artwork size, whatever the credits underneath: room is always
        // kept for the title and two lines of credits. The column is only as
        // wide as the artwork; the pane on the right has the rest.
        layout.addOnLayoutChangeListener { view, _, _, _, _, _, _, _, _ ->
            val titleHeight = trackTitle.lineHeight + trackTitle.paddingTop + trackTitle.paddingBottom
            val creditsHeight = trackSubtitle.getChildAt(0).let { (it as TextView).lineHeight * 2 }
            val available = (view.height - titleHeight - creditsHeight - dp(16)).coerceAtLeast(0)
            val side = minOf(((view.width - dp(32)) * .4f).toInt(), available, dp(560)).coerceAtLeast(0)
            val params = cover.layoutParams
            if (params.width != side) {
                params.width = side
                params.height = side
                cover.layoutParams = params
                details.layoutParams = (details.layoutParams as LinearLayout.LayoutParams).apply { width = side }
                // The words line up with the artwork, no wider.
                for (words in listOf(trackTitle, trackSubtitle)) {
                    words.layoutParams = (words.layoutParams as LinearLayout.LayoutParams).apply { width = side }
                }
            }
        }

        val panel = FrameLayout(this)
        playerPanel = panel
        layout.addView(panel, LinearLayout.LayoutParams(0, -1, 1f).apply { leftMargin = dp(32) })
        lyrics = TvLyricsView(this, regular, lyricFace, ink, muted, phosphor).apply { visibility = View.GONE }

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
        if (which != Pane.BROWSE) {
            if (transferringGridFocus) return
            closeAlbumGrid()
            browsePopularityJob?.cancel()
        }
        val panel = playerPanel ?: return
        if (pane == which) return
        if (pane == Pane.QUEUE) clearQueuePane()
        if (pane == Pane.SEARCH) searchJob?.cancel()
        if (pane == Pane.BROWSE) browseJob?.cancel()
        browseArtJob?.cancel()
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
                intArrayOf(ink, phosphor, ink),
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
        keepAwake(reply)
        if (screen == Screen.PLAYER) {
            paintPlayer()
            if (queueStamp != null && reply.optString("playlist_timestamp") != queueStamp) loadQueuePane()
        }
    }

    /**
     * While Trill plays, keep the TV from going to sleep for lack of remote
     * presses, as video apps do; and if this TV's own player has dropped out
     * (its audio output went away in standby), start it again.
     */
    private fun keepAwake(reply: JSONObject) {
        val playing = reply.optString("mode") == "play"
        if (playing) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val now = SystemClock.elapsedRealtime()
        if (reply.optInt("player_connected", 1) == 0 && reply.optInt("power", 0) == 1 && now - lastReconnect > 5_000) {
            lastReconnect = now
            connectPlayer()
        }
    }

    private var lastReconnect = 0L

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
        val names = if (track == null) "" else listOf(artistName, secondary).filter(String::isNotBlank).distinct().joinToString(" · ")
        subtitle?.show(when {
            track == null -> "Search your Trill library"
            year.isEmpty() || names.isEmpty() -> names + year
            // No-break spaces keep the year with the end of the album's name.
            else -> "$names\u00A0·\u00A0$year"
        })
        if (nowCardTitle?.text?.contentEquals(heading) != true) nowCardTitle?.text = heading
        if (nowCardArtist?.text?.contentEquals(names) != true) nowCardArtist?.text = names
        val yearLabel = if (year.isEmpty() || names.isEmpty()) year else " · $year"
        if (nowYear.text != yearLabel) nowYear.text = yearLabel
        paintQueueModes()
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
        val url = track?.optString("url").orEmpty()
        loadLyrics(when {
            // Podcasts and recorded radio show their episode's notes instead.
            id < 0 && songStart == 0L && url.isNotBlank() -> listOf(NOTES, "url:$url")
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
        nowCardArt?.scaleType = ImageView.ScaleType.CENTER_INSIDE
        nowCardArt?.setImageResource(R.drawable.trill_tv_wren)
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
                nowCardArt?.setImageBitmap(thumbnail)
                nowCardArt?.scaleType = ImageView.ScaleType.CENTER_CROP
            }
        }
    }

    private companion object { const val NOTES = "episodenotes" }

    private fun loadLyrics(request: List<String>?) {
        if (lyricsRequest == request) return
        lyricsRequest = request
        lyricsJob?.cancel()
        val view = lyrics ?: return
        val notes = request?.firstOrNull() == NOTES
        view.message(if (request == null) null else if (notes) "Loading notes…" else "Loading lyrics…")
        if (request == null) return
        lyricsJob = lifecycleScope.launch {
            // On a tour, the stop's story takes the lyrics' place.
            val (tour, data) = withContext(Dispatchers.IO) {
                val account = connection.account ?: return@withContext null to null
                val track = request.first().takeIf { !notes && it.startsWith("track_id:") }?.removePrefix("track_id:")
                track?.let { tourNow(account, it) }?.let { return@withContext it to null }
                null to runCatching {
                    if (notes) connection.rpc(account, "", NOTES, *request.drop(1).toTypedArray())
                    else connection.rpc(account, "", "lyrics", *request.toTypedArray())
                }.getOrNull()
            }
            if (lyrics === view && lyricsRequest == request) {
                when {
                    tour != null -> view.tour(tour, ::tourImage)
                    notes -> view.notes(data?.optString("description").orEmpty())
                    else -> view.show(data)
                }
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
        val elapsed = if (songStart > 0) System.currentTimeMillis() - songStart else (position * 1000).toLong()
        if (pane == Pane.LYRICS) lyrics?.follow(elapsed, (duration * 1000).toLong())
        if (nowOverlay.visibility == View.VISIBLE) visualLyrics.follow(lyrics?.timed.orEmpty(), elapsed)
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
                val slots = ArrayList<ArtSlot>()
                for ((label, tag, items) in sections) {
                    val rows = items.rows()
                    if (rows.isNotEmpty()) results.addView(text(label, 22, muted, true))
                    for (item in rows) {
                        val name = item.optString(if (tag == "track_id") "title" else "album")
                        val artist = item.optString("artist")
                        val id = item.optLong("id", -1)
                        val artTrack = if (tag == "track_id") id.toString() else item.optString("artwork_track_id")
                        val icon = if (artTrack.isBlank() || artTrack == "-1") "" else "/music/$artTrack/cover_144x144_m.jpg"
                        val load = listOf<Any>("playlistcontrol", "cmd:load", "$tag:$id")
                        val actions = RowActions(listOf(name, artist).filter(String::isNotBlank).joinToString(" · "), load, listOf("playlistcontrol", "cmd:insert", "$tag:$id"),
                            listOf("playlistcontrol", "cmd:add", "$tag:$id"), null)
                        val entry = listRow(name, artist, icon, actions, slots) { play(*load.toTypedArray()) }
                        results.addView(entry, itemParams(twoLines = artist.isNotBlank()))
                        if (first == null) first = entry
                    }
                }
                browseArtJob?.cancel()
                browseArtJob = loadListArt(results.parent as ScrollView, slots)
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
        // Older Trill servers published the music menu under sqMusic.
        val music = node("myMusic").ifEmpty { node("sqMusic") }
        // Tours sit with the music, just after Random.
        val items = toursItem()?.let { tours ->
            val at = music.indexOfFirst { it.label.contains("Random", ignoreCase = true) } + 1
            music.toMutableList().apply { add(if (at == 0) size else at, tours) }
        } ?: music
        items to items.size
    }

    // ------------------------------------------------------------ tours
    private suspend fun getJson(path: String): JSONObject? = withContext(Dispatchers.IO) {
        val account = connection.account ?: return@withContext null
        runCatching {
            connection.webRequest(account.server, path).use { if (it.isSuccessful) JSONObject(it.body?.string().orEmpty()) else null }
        }.getOrNull()
    }

    private suspend fun toursItem(): BrowseItem? {
        val data = getJson("/api/tours") ?: return null
        if (!data.optBoolean("enabled")) return null
        val tours = data.optJSONArray("tours").rows()
        if (tours.isEmpty()) return null
        return BrowseItem("Tours", "${tours.size} tours, told song by song", localIcon = R.drawable.trill_tv_tours, open = BrowseLevel("Tours") {
            tours.map { t ->
                val cover = t.optJSONObject("cover")?.optString("url")?.takeIf(String::isNotBlank)
                    ?: t.optLong("cover_track", -1).takeIf { it >= 0 }?.let { "/music/$it/cover_144x144_m.jpg" }.orEmpty()
                val have = t.optInt("have"); val total = t.optInt("total")
                // The count goes first: a long subtitle is cut short.
                val detail = listOf(if (have < total) "You have $have of $total songs" else "$total songs", t.optString("subtitle"))
                    .filter(String::isNotBlank).joinToString(" · ")
                BrowseItem(t.optString("title"), detail, open = tourLevel(t.optString("id"), t.optString("title")), icon = cover)
            }.let { it to it.size }
        })
    }

    /** A tour: start it, or start from any stop whose song is in the library. */
    private fun tourLevel(id: String, title: String) = BrowseLevel(title) {
        val tour = getJson("/api/tours/${Uri.encode(id)}") ?: throw IOException("Couldn't load the tour")
        val stops = tour.optJSONArray("stops").rows()
        val have = stops.count { it.optJSONObject("track") != null }
        val items = ArrayList<BrowseItem>()
        items += BrowseItem("Start the tour", if (have < stops.size) "You have $have of the ${stops.size} songs" else "${stops.size} songs",
            action = { startTour(tour, 0) })
        tour.optString("summary").takeIf(String::isNotBlank)?.let { items += BrowseItem(it) }
        stops.forEachIndexed { index, stop ->
            val song = stop.optJSONObject("song")
            val line = "${song?.optString("title")} · ${song?.optString("artist")}"
            val n = stop.optInt("n", index)
            items += if (stop.optJSONObject("track") != null) {
                BrowseItem("${index + 1}. ${stop.optString("title")}", line, action = { startTour(tour, n) })
            } else BrowseItem("${index + 1}. ${stop.optString("title")}", "$line · not in your library")
        }
        items to items.size
    }

    private fun startTour(tour: JSONObject, from: Int) {
        val stops = tour.optJSONArray("stops").rows()
        val missing = stops.count { it.optJSONObject("track") == null }
        val go: () -> Unit = {
            act {
                ensurePlayer()
                val account = requireNotNull(connection.account)
                val body = JSONObject().put("player", connection.playerId).put("from", from).toString()
                    .toRequestBody("application/json".toMediaType())
                withContext(Dispatchers.IO) {
                    connection.webRequest(account.server, "/api/tours/${Uri.encode(tour.optString("id"))}/play", "POST", body).use { response ->
                        val reply = runCatching { JSONObject(response.body?.string().orEmpty()) }.getOrDefault(JSONObject())
                        check(response.isSuccessful) { reply.optString("error", "Couldn't start the tour") }
                    }
                }
                // The first song may be the one already playing: fetch its stop afresh.
                lyricsRequest = null
                updateStatus()
                backToLyrics()
            }
        }
        if (missing == 0) go()
        else choose("You don't have $missing of the ${stops.size} songs on this tour. The tour can carry on without them.",
            listOf("Carry on" to go, "Cancel" to {}))
    }

    /** A question with a few answers, styled like the row options. */
    private fun choose(question: String, answers: List<Pair<String, () -> Unit>>) {
        val dialog = Dialog(this)
        val box = column().apply {
            setPadding(dp(26), dp(22), dp(26), dp(20))
            background = surface(black, 8, panel)
        }
        box.addView(text(question, 21, ink).apply { setPadding(dp(4), 0, dp(4), dp(14)) })
        val options = answers.map { (label, run) ->
            button(label) { dialog.dismiss(); run() }.apply {
                gravity = Gravity.CENTER_VERTICAL or Gravity.START
                id = View.generateViewId()
            }.also { box.addView(it, itemParams()) }
        }
        options.first().nextFocusUpId = options.last().id
        options.last().nextFocusDownId = options.first().id
        dialog.setContentView(box, ViewGroup.LayoutParams(dp(560), -2))
        dialog.window?.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
        dialog.show()
        options.first().requestFocus()
    }

    /** The tour stop for a track, when this player is on a tour and the track is one of its stops. */
    private fun tourNow(account: Account, track: String): JSONObject? = runCatching {
        connection.webRequest(account.server, "/api/tours/now?player=${Uri.encode(connection.playerId)}&track=$track").use { response ->
            if (response.isSuccessful) JSONObject(response.body?.string().orEmpty()).takeIf { it.has("stop") } else null
        }
    }.getOrNull()

    private fun tourImage(url: String, show: (Bitmap) -> Unit) {
        val account = connection.account ?: return
        lifecycleScope.launch {
            val bitmap = withContext(Dispatchers.IO) {
                runCatching { connection.playbackArtwork(account, url)?.let { BitmapFactory.decodeByteArray(it, 0, it.size) } }.getOrNull()
            }
            if (bitmap != null) show(bitmap)
        }
    }

    private fun menuItem(item: JSONObject, node: ((String) -> List<BrowseItem>)? = null): BrowseItem {
        val lines = item.optString("text").split('\n').map(String::trim).filter(String::isNotEmpty)
        val label = lines.firstOrNull().orEmpty()
        val detail = lines.drop(1).joinToString(" · ")
        if (item.optInt("isANode") == 1 && node != null) {
            val id = item.optString("id")
            val icon = item.optString("icon").takeIf(String::isNotBlank)?.let { if (it.contains("://") || it.startsWith("/")) it else "/$it" }.orEmpty()
            return BrowseItem(label, open = BrowseLevel(label) { node(id).let { it to it.size } }, icon = icon)
        }
        if (item.has("input")) return BrowseItem(label, detail, search = true)
        val actions = item.optJSONObject("actions")
        val go = actions?.optJSONObject("go")
        val play = actions?.optJSONObject("play")
        val playNow = play?.let { menuCommand(it) }
        val key = item.optString("textkey")
        val params = go?.optJSONObject("params")
        val albumId = params?.takeIf { it.optString("mode") == "tracks" && it.optString("library_id") != "audiobooks" }
            ?.optLong("album_id", -1)?.takeIf { it >= 0 }
        // The item says what it is; servers before 0.1.9 said so in its + menu.
        val trackId = (item.optJSONObject("params") ?: actions?.optJSONObject("more")?.optJSONObject("params"))
            ?.optString("track_id")?.takeIf(String::isNotBlank)
        val next = actions?.optJSONObject("add-hold")?.let { menuCommand(it) }
        val add = actions?.optJSONObject("add")?.let { menuCommand(it) }
        val icon = item.optString("icon-id").takeIf(String::isNotBlank)?.let { "/music/$it/cover_144x144_m.jpg" }
            ?: item.optString("icon").takeIf(String::isNotBlank)?.let { if (it.contains("://") || it.startsWith("/")) it else "/$it" }
            ?: ""
        return when {
            go != null && !go.has("nextWindow") -> BrowseItem(label, detail, open = BrowseLevel(label, albumId) { offset -> menuPage(go, offset) },
                play = playNow, next = next, add = add, icon = icon, randomAlbums = item.optString("id") == "sqRandomAlbums")
            go != null -> BrowseItem(label, detail, run = menuCommand(go), nowPlaying = go.optString("nextWindow") == "nowPlaying",
                play = playNow, next = next, add = add, icon = icon)
            play != null -> BrowseItem(label, detail, run = playNow, nowPlaying = true, next = next, add = add, play = playNow, icon = icon)
            else -> BrowseItem(label, detail, icon = icon)
        }.copy(key = key, trackId = trackId)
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

    private fun openAlbumGrid() {
        val account = connection.account ?: return
        closeAlbumGrid()
        val grid = TvAlbumGrid(this, lifecycleScope, strong, albums = {
            send("albums", 0, 100, "sort:random", "tags:aj").optJSONArray("albums_loop").rows().mapNotNull { album ->
                val id = album.optLong("id", -1)
                if (id < 0) return@mapNotNull null
                val track = album.optLong("artwork_track_id", -1)
                val cover = if (track >= 0) "/music/$track/cover_320x320_m.jpg" else ""
                TvAlbumGrid.Album(id, album.optString("album"), album.optString("artist"), cover)
            }
        }, artwork = { path ->
            withContext(Dispatchers.IO) {
                connection.playbackArtwork(account, path)?.let { bytes ->
                    BitmapFactory.decodeByteArray(bytes, 0, bytes.size,
                        BitmapFactory.Options().apply { inPreferredConfig = Bitmap.Config.RGB_565 })
                }
            }
        }, open = ::openGridAlbum)
        albumGrid = grid
        stage.addView(grid, FrameLayout.LayoutParams(-1, -1))
        showAlbumGrid()
        grid.start()
    }

    private fun playGridAlbum(): Boolean {
        val album = albumGrid?.takeIf { it.visibility == View.VISIBLE }?.selectedAlbum ?: return false
        play("playlistcontrol", "cmd:load", "album_id:${album.id}", "restart:1")
        return true
    }

    private fun openGridAlbum(album: TvAlbumGrid.Album) {
        val grid = albumGrid ?: return
        val level = BrowseLevel(album.title, album.id) { offset ->
            val reply = send("browselibrary", "items", offset, BROWSE_PAGE, "menu:1", "mode:tracks", "album_id:${album.id}")
            val rows = reply.optJSONArray("item_loop").rows().map { menuItem(it) }
            rows to reply.optInt("count", offset + rows.size)
        }
        albumGridDetails = level
        browseStack += level
        transferringGridFocus = true
        try {
            root.visibility = View.VISIBLE
            tabs[Pane.BROWSE]?.requestFocus()
            grid.visibility = View.GONE
            openBrowse(focusList = true)
        } finally {
            transferringGridFocus = false
        }
    }

    private fun showAlbumGrid() {
        val grid = albumGrid ?: return
        transferringGridFocus = true
        try {
            root.animate().cancel()
            root.alpha = 1f
            showNowOverlay(false)
            grid.visibility = View.VISIBLE
            grid.requestFocus()
            root.visibility = View.INVISIBLE
        } finally {
            transferringGridFocus = false
        }
    }

    private fun closeAlbumGrid(restoreFocus: Boolean = false) {
        val grid = albumGrid ?: return
        albumGrid = null
        albumGridDetails = null
        grid.close()
        stage.removeView(grid)
        root.visibility = View.VISIBLE
        if (restoreFocus) albumGridButton?.takeIf { it.isAttachedToWindow }?.requestFocus()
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
        val scroller = results.parent as ScrollView
        val badge = text("", 64, ink, true).apply {
            gravity = Gravity.CENTER
            background = surface(signal, 8)
            visibility = View.GONE
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        panel.addView(badge, FrameLayout.LayoutParams(dp(120), dp(120), Gravity.CENTER))
        val slots = ArrayList<ArtSlot>()
        val jump = LetterJump(results, badge)
        letterJump = jump
        var tail: View? = null
        val popularityRows = mutableMapOf<String, Button>()
        var scores = level.albumId?.let(albumPopularity::get)
        lateinit var loadMore: (Int?) -> Unit

        fun add(from: Int, focusAt: Int?) {
            tail?.let(results::removeView)
            tail = null
            if (level.items.isEmpty()) results.addView(text("Nothing here", 22, muted))
            for (index in from until level.items.size) {
                val item = level.items[index]
                val entry = if (item.open == null && item.run == null && item.action == null && !item.search) {
                    text(listOf(item.label, item.detail).filter(String::isNotBlank).joinToString("  ·  "), 21, muted, true)
                        .apply { setPadding(dp(4), dp(14), 0, dp(2)) }
                } else {
                    val open: () -> Unit = {
                        level.focus = index
                        when {
                            item.action != null -> item.action.invoke()
                            item.search -> { tabs[Pane.SEARCH]?.requestFocus(); enterPane(Pane.SEARCH) }
                            item.open != null -> { browseStack += item.open; openBrowse(focusList = true) }
                            item.nowPlaying -> play(*checkNotNull(item.run).toTypedArray())
                            else -> act { ensurePlayer(); send(*checkNotNull(item.run).toTypedArray()); updateStatus() }
                        }
                    }
                    val actions = RowActions(listOf(item.label, item.detail).filter(String::isNotBlank).joinToString(" · "), item.play, item.next, item.add, open.takeIf { item.open != null })
                    listRow(item.label, item.detail, item.icon, actions, slots, item.localIcon) { open() }.also { row ->
                        jump.rows += row to sortLetter(item)
                        if (level.albumId != null) item.trackId?.let { id ->
                            popularityRows[id] = row
                            scores?.get(id)?.let { addPopularityBar(row, it) }
                        }
                        // Fetch the next page before the end comes into view.
                        row.setOnFocusChangeListener { _, focused ->
                            if (focused && index >= level.items.size - 12 && level.total > level.items.size) loadMore(null)
                        }
                    }
                }
                if (item.randomAlbums) {
                    val bar = row().apply { gravity = Gravity.CENTER_VERTICAL }
                    val grid = iconButton("Random albums grid", R.drawable.trill_tv_grid) {
                        level.focus = index
                        openAlbumGrid()
                    }.apply { id = View.generateViewId() }
                    entry.id = View.generateViewId()
                    entry.nextFocusRightId = grid.id
                    grid.nextFocusLeftId = entry.id
                    bar.addView(entry, LinearLayout.LayoutParams(0, -1, 1f))
                    bar.addView(grid, LinearLayout.LayoutParams(dp(54), -1).apply { marginStart = dp(8) })
                    results.addView(bar, itemParams(twoLines = item.detail.isNotBlank()))
                    albumGridButton = grid
                } else {
                    results.addView(entry, if (entry is Button) itemParams(twoLines = item.detail.isNotBlank()) else LinearLayout.LayoutParams(-1, -2))
                }
                if (index == focusAt) entry.post { if (entry.isFocusable) entry.requestFocus() else entry.focusSearch(View.FOCUS_DOWN)?.requestFocus() }
            }
            browseArtJob?.cancel()
            browseArtJob = loadListArt(scroller, slots)
            if (level.total > level.items.size) {
                tail = text("Loading more…", 20, muted).apply { setPadding(dp(4), dp(14), 0, dp(14)) }
                results.addView(tail)
            }
        }

        loadMore = { focusAt ->
            if (browseJob?.isActive != true) browseJob = act {
                val from = level.items.size
                val (items, total) = level.load(from)
                level.items += items
                level.total = if (items.isEmpty()) level.items.size else total
                if (pane == Pane.BROWSE && browseStack.lastOrNull() === level && letterJump === jump) {
                    if (from == 0) results.removeAllViews()
                    add(from, focusAt)
                }
            }
        }
        jump.more = { if (level.total > level.items.size) loadMore(null) }

        if (level.total < 0) {
            results.addView(text("Loading…", 22, muted))
            loadMore(if (focusList) 0 else null)
        } else add(0, if (focusList) level.focus else null)

        if (level.albumId != null && scores == null) {
            browsePopularityJob = lifecycleScope.launch {
                val loaded = try {
                    popularityLevels(send("albumpopularity", "album_id:${level.albumId}").optJSONObject("tracks"))
                } catch (error: Exception) {
                    if (error is CancellationException) throw error
                    return@launch
                }
                albumPopularity.put(level.albumId, loaded)
                if (letterJump === jump && pane == Pane.BROWSE) {
                    scores = loaded
                    popularityRows.forEach { (id, entry) -> loaded[id]?.let { addPopularityBar(entry, it) } }
                }
            }
        }
    }

    /** Match the web album view's scale, leaving rows plain when there is no comparison to show. */
    private fun popularityLevels(tracks: JSONObject?): Map<String, Int> {
        if (tracks == null) return emptyMap()
        val values = tracks.keys().asSequence().mapNotNull { id ->
            tracks.optDouble(id).takeIf { it.isFinite() && it > 0 }?.let { id to it }
        }.toMap()
        val low = values.values.minOrNull() ?: return emptyMap()
        val high = values.values.maxOrNull() ?: return emptyMap()
        if (high <= low) return emptyMap()
        return values.mapValues { (_, value) -> (800 + 9200 * ((value - low) / (high - low))).roundToInt() }
    }

    private fun addPopularityBar(entry: Button, level: Int) {
        val fill = ClipDrawable(StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), surface(Color.argb(56, 0, 0, 0), 7))
            addState(intArrayOf(), surface(Color.argb(31, 243, 246, 244), 7))
        }, Gravity.START, ClipDrawable.HORIZONTAL).apply { this.level = level }
        val padding = intArrayOf(entry.paddingStart, entry.paddingTop, entry.paddingEnd, entry.paddingBottom)
        entry.background = LayerDrawable(arrayOf(entry.background, fill))
        entry.setPaddingRelative(padding[0], padding[1], padding[2], padding[3])
        val trackName = entry.contentDescription ?: entry.text
        entry.contentDescription = "$trackName, relative popularity ${level / 100} out of 100"
    }

    /** The letter a row sorts under: the server's sort key, else its name
     *  without a leading "The". Digits and symbols all count as "#". */
    private fun sortLetter(item: BrowseItem): Char {
        val source = item.key.ifBlank { item.label.trim().removePrefix("The ").removePrefix("the ") }
        val first = source.firstOrNull { it.isLetterOrDigit() }?.uppercaseChar() ?: '#'
        return if (first.isLetter()) first else '#'
    }

    private var letterJump: LetterJump? = null

    /**
     * Holding up or down in a long list moves a row at a time at first, then,
     * after a moment, a letter at a time, showing the letter.
     */
    private inner class LetterJump(val results: LinearLayout, val badge: TextView) {
        val rows = ArrayList<Pair<View, Char>>()
        var more: () -> Unit = {}
        private var lastJump = 0L

        fun key(event: KeyEvent): Boolean {
            val down = when (event.keyCode) {
                KeyEvent.KEYCODE_DPAD_DOWN -> true
                KeyEvent.KEYCODE_DPAD_UP -> false
                else -> return false
            }
            val focused = currentFocus ?: return false
            val at = rows.indexOfFirst { it.first === focused }
            if (at < 0 || rows.size < 30) return false
            if (event.action == KeyEvent.ACTION_UP) {
                if (badge.visibility != View.VISIBLE) return false
                badge.animate().alpha(0f).setDuration(400).withEndAction { badge.visibility = View.GONE }.start()
                return true
            }
            if (event.repeatCount == 0 || event.eventTime - event.downTime < HOLD_MS) return false
            if (event.eventTime - lastJump < STEP_MS) return true
            lastJump = event.eventTime
            val letter = rows[at].second
            val target = if (down) {
                val next = (at + 1 until rows.size).firstOrNull { rows[it].second != letter }
                if (next == null) { more(); show(letter); return true }
                next
            } else {
                val previous = (at - 1 downTo 0).firstOrNull { rows[it].second != letter }
                if (previous == null) 0 else {
                    val other = rows[previous].second
                    var start = previous
                    while (start > 0 && rows[start - 1].second == other) start--
                    start
                }
            }
            rows[target].first.requestFocus()
            show(rows[target].second)
            return true
        }

        private fun show(letter: Char) {
            badge.animate().cancel()
            badge.alpha = 1f
            badge.text = letter.toString()
            badge.visibility = View.VISIBLE
        }
    }

    private fun openBrowse(focusList: Boolean) {
        val panel = playerPanel ?: return
        browseJob?.cancel()
        browsePopularityJob?.cancel()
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
        val baby = button("Baby mode Off", compact = true) {
            val enabled = status?.opt("baby_mode") as? Boolean ?: return@button
            if (babyModeJob?.isActive == true) return@button
            babyModeJob = act {
                playerPrefs(JSONObject().put("baby_mode", !enabled))
                updateStatus()
            }
        }.apply { id = View.generateViewId() }
        babyControl = baby
        tools.addView(baby, LinearLayout.LayoutParams(-2, dp(48)).apply { marginStart = dp(9) })
        pane.addView(tools, LinearLayout.LayoutParams(-1, -2))
        paintQueueModes()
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
            // A mode change can remove tracks. Keep focus on the switch.
            if (results.hasFocus()) holdFocus()
            results.removeAllViews()
            queueStamp = queue.optString("playlist_timestamp")
            queueCurrent = -1
            val entries = queue.optJSONArray("playlist_loop").rows()
            queueRows = entries.mapIndexed { index, item ->
                val position = item.optInt("playlist index", start + index)
                val entry = queueRow(item) {
                    // Select on the song that's playing pauses it (and resumes it).
                    val now = status
                    if (now != null && now.optInt("playlist_cur_index", -1) == position && now.optString("mode") in setOf("play", "pause")) {
                        act { send("pause", if (now.optString("mode") == "play") 1 else 0); updateStatus() }
                    } else act { ensurePlayer(); send("playlist", "index", position); updateStatus() }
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
                        babyControl?.nextFocusDownId = initial.id
                        loadQueueArt(scroller, queueRows.values)
                    }
                }
            }
        }
    }

    private fun paintQueueModes() {
        val current = status
        val mode = current?.optString("playlist mode")
        djControl?.showMode("DJ", when (mode) {
            "on" -> true
            "off" -> false
            else -> null
        })
        babyControl?.showMode("Baby mode", current?.opt("baby_mode") as? Boolean)
    }

    private fun Button.showMode(name: String, enabled: Boolean?) {
        visibility = if (enabled == null) View.GONE else View.VISIBLE
        if (enabled == null) return
        // Setting the same text again still lays the screen out again, which
        // restarts the title's marquee.
        val label = if (enabled) "$name On" else "$name Off"
        if (!text.contentEquals(label)) text = label
        contentDescription = if (enabled) "$name on. Turn off" else "$name off. Turn on"
    }

    private fun clearQueuePane() {
        queueLoadJob?.cancel()
        queueArtJob?.cancel()
        queuePane = null
        queueResults = null
        queueStamp = null
        djControl = null
        babyControl = null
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
            addState(intArrayOf(android.R.attr.state_focused), ColorDrawable(Color.argb(56, 0, 0, 0)))
            addState(intArrayOf(), ColorDrawable(Color.argb(51, 124, 255, 230)))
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
            setBackgroundColor(black)
            scaleType = ImageView.ScaleType.FIT_CENTER
        }
        content.addView(cover, LinearLayout.LayoutParams(dp(53), dp(53)))
        val details = column().apply {
            isDuplicateParentStateEnabled = true
            setPadding(dp(14), 0, dp(14), 0)
        }
        details.addView(text(title, 23, ink, bold = true).queueText(ink, playing = phosphor))
        if (artist.isNotEmpty()) details.addView(text(artist, 17, muted).queueText(muted))
        content.addView(details, LinearLayout.LayoutParams(0, -2, 1f))
        content.addView(text(duration, 19, muted).queueText(muted).apply { gravity = Gravity.END },
            LinearLayout.LayoutParams(dp(76), -2))
        val marker = ImageView(this).apply {
            setImageResource(R.drawable.trill_tv_play)
            imageTintList = queueColors(phosphor)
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

    private fun TextView.queueText(color: Int, playing: Int = color): TextView = apply {
        isDuplicateParentStateEnabled = true
        setTextColor(queueColors(color, playing))
        maxLines = 1
        ellipsize = TextUtils.TruncateAt.END
    }

    private fun queueColors(color: Int, playing: Int = color) = ColorStateList(
        arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf(android.R.attr.state_activated), intArrayOf()),
        intArrayOf(ink, playing, color),
    )

    private fun paintQueue() {
        val current = status ?: return
        val index = current.optInt("playlist_cur_index", -1)
        if (index != queueCurrent) {
            // Someone looking at the queue follows the song that's now playing.
            val following = queueCurrent >= 0 && queueRows.values.any { it.row.hasFocus() }
            queueRows[queueCurrent]?.mark(false)
            queueRows[index]?.mark(true)
            queueCurrent = index
            if (following) {
                val row = queueRows[index]?.row
                if (row != null) {
                    row.requestFocus()
                    (row.parent?.parent as? ScrollView)?.let { scroller ->
                        scroller.smoothScrollTo(0, (row.top - scroller.height / 3).coerceAtLeast(0))
                    }
                } else {
                    // Outside the rows shown: load the queue around it.
                    queueStamp = null
                    loadQueuePane()
                }
            }
        }
        val duration = current.optDouble("duration", 0.0)
        queueRows[index]?.fill?.level =
            if (duration > 0) (playbackPosition(current, duration) / duration * 10_000).toInt() else 0
    }

    private fun loadQueueArt(scroller: ScrollView, rows: Collection<QueueRow>) {
        queueArtJob = loadListArt(scroller, rows.map { entry ->
            ArtSlot(entry.row, entry.artSource, entry.artKey) { entry.cover.setImageBitmap(it) }
        })
    }

    /** Load each slot's picture once it's near the visible part of the list. */
    private fun loadListArt(scroller: ScrollView, slots: List<ArtSlot>): Job? {
        val account = connection.account ?: return null
        val job = Job(lifecycleScope.coroutineContext[Job])
        val scope = CoroutineScope(lifecycleScope.coroutineContext + job)
        val requested = mutableSetOf<String>()
        val byArt = slots.groupBy { it.key }
        fun loadVisible() {
            if (!job.isActive || !scroller.isAttachedToWindow || scroller.height == 0) return
            val top = scroller.scrollY - dp(76)
            val bottom = scroller.scrollY + scroller.height + dp(76)
            for (slot in slots) {
                if (slot.source.isBlank() || slot.view.bottom <= top || slot.view.top >= bottom) continue
                val key = "${account.server}/${slot.key}"
                val cached = queueArtCache.get(key)
                if (cached != null) {
                    slot.show(cached)
                } else if (requested.add(key)) {
                    scope.launch {
                        val bitmap = queueArtSlots.withPermit {
                            withContext(Dispatchers.IO) {
                                runCatching {
                                    connection.playbackArtwork(account, slot.source)?.let {
                                        BitmapFactory.decodeByteArray(it, 0, it.size)
                                    }
                                }.getOrNull()
                            }
                        }
                        if (bitmap != null) {
                            queueArtCache.put(key, bitmap)
                            byArt[slot.key]?.forEach { it.show(bitmap) }
                        }
                    }
                }
            }
        }
        scroller.setOnScrollChangeListener { _, _, _, _, _ -> loadVisible() }
        scroller.doOnPreDraw { loadVisible() }
        return job
    }

    /** A list row with a picture: artwork when there is some, otherwise the
     *  name's first letter. Select opens or plays it, holding select (or the
     *  play key) offers the choices, and the play key plays it. */
    private fun listRow(
        name: String, detail: String, icon: String, actions: RowActions,
        slots: MutableList<ArtSlot>, iconResource: Int = 0, action: () -> Unit,
    ): Button {
        val side = dp(41)
        val entry = if (detail.isBlank()) listButton(name, detail, action) else twoLineButton(name, detail, action)
        entry.tag = actions
        entry.compoundDrawablePadding = dp(14)
        entry.setPadding(dp(8), 0, dp(17), 0)
        fun picture(bitmap: Bitmap) = BitmapDrawable(resources, bitmap).apply { setBounds(0, 0, side, side) }
        val initial = if (iconResource != 0) BitmapFactory.decodeResource(resources, iconResource) else initialTile(name)
        entry.setCompoundDrawablesRelative(picture(initial), null, null, null)
        if (icon.isNotBlank()) slots += ArtSlot(entry, icon, icon) { bitmap ->
            entry.setCompoundDrawablesRelative(picture(bitmap), null, null, null)
        }
        if (actions.play != null || actions.next != null || actions.add != null) {
            entry.setOnLongClickListener { showRowOptions(actions); true }
        }
        return entry
    }

    /** A row with its title on top and the artist (or album) underneath, in a
     *  lighter, smaller type. Each line is cut short on its own. */
    private fun twoLineButton(name: String, detail: String, action: () -> Unit) =
        button(name, action = action).apply {
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            maxLines = 2
            ellipsize = null
            setLineSpacing(0f, .92f)
            contentDescription = "$name, $detail"
            // Whole pixels, so a line is measured at exactly the size it's drawn.
            val small = (textSize * .78f).roundToInt()
            fun lines(width: Int) {
                val room = (width - totalPaddingLeft - totalPaddingRight).toFloat().coerceAtLeast(1f)
                val top = TextUtils.ellipsize(name, paint, room, TextUtils.TruncateAt.END)
                val under = android.text.TextPaint(paint).apply { textSize = small.toFloat(); typeface = regular }
                val bottom = TextUtils.ellipsize(detail, under, room, TextUtils.TruncateAt.END)
                text = android.text.SpannableStringBuilder(top).append('\n').append(bottom).apply {
                    val from = top.length + 1
                    setSpan(android.text.style.TextAppearanceSpan(null, 0, small, queueColors(muted), null), from, length, 0)
                    setSpan(android.text.style.TypefaceSpan(regular), from, length, 0)
                }
            }
            text = "$name\n$detail"
            addOnLayoutChangeListener { view, left, _, right, _, oldLeft, _, oldRight, _ ->
                if (right - left != oldRight - oldLeft) view.post { lines(right - left) }
            }
        }

    private val tileCache = LruCache<String, Bitmap>(40)

    /** The first letter of a name on a coloured square, for rows without artwork. */
    private fun initialTile(name: String): Bitmap {
        val letter = name.trim().removePrefix("The ").firstOrNull { it.isLetterOrDigit() }?.uppercase() ?: "♪"
        tileCache.get(letter)?.let { return it }
        val size = dp(41)
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val shades = intArrayOf(Color.rgb(74, 82, 78), Color.rgb(91, 14, 60), Color.rgb(20, 78, 70), Color.rgb(122, 22, 11))
        canvas.drawColor(shades[(letter.hashCode() and 0x7fffffff) % shades.size])
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = ink
            typeface = strong
            textSize = size * .5f
            textAlign = Paint.Align.CENTER
        }
        canvas.drawText(letter, size / 2f, size / 2f - (paint.descent() + paint.ascent()) / 2, paint)
        tileCache.put(letter, bitmap)
        return bitmap
    }

    private fun audioScreen() {
        frame(Screen.AUDIO)
        body.addView(text("Audio output", 36, ink, true))
        val results = list(body)
        val report = TvAudio.inspect(getSystemService(AudioManager::class.java), TvPlaybackService.audioDevice)
        results.addView(text(report.route, 27, phosphor, true))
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
        if (report.direct.isEmpty()) results.addView(text("Android reported no direct HDMI formats for this route.", 21, muted)
            .apply { setPadding(0, dp(16), 0, dp(4)) })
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
        controls.addView(minus, LinearLayout.LayoutParams(-2, dp(52)))
        controls.addView(value, LinearLayout.LayoutParams(dp(105), -2))
        controls spaced plus
        controls spaced reset
        parent.addView(controls)
        act { showDelay(speakerDelay()) }
    }

    private suspend fun speakerDelay(ms: Int? = null): Int {
        val data = playerPrefs(ms?.let { JSONObject().put("sync_delay_ms", it) })
        return ms ?: data.getInt("sync_delay_ms")
    }

    private suspend fun playerPrefs(changes: JSONObject?): JSONObject = withContext(Dispatchers.IO) {
        val account = requireNotNull(connection.account)
        val path = "/api/players/${connection.playerId}/prefs"
        val request = changes?.toString()?.toRequestBody("application/json".toMediaType())
        connection.webRequest(account.server, path, if (request == null) "GET" else "PUT", request).use { response ->
            val data = runCatching { JSONObject(response.body?.string().orEmpty()) }.getOrDefault(JSONObject())
            check(response.isSuccessful && (changes == null || data.optBoolean("ok"))) {
                data.optString("error", "Couldn't access player settings")
            }
            data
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
        content.addView(text("MilkDrop visualisations by projectM (LGPL-2.1)", 19, muted).apply { setPadding(0, dp(4), 0, 0) })
        content.addView(text("Privacy policy: trillplayer.com/privacy", 19, muted).apply { setPadding(0, dp(4), 0, dp(8)) })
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
        body.addView(text("This app is a client for the Trill music server. If you don’t have one yet, set one up first: trillplayer.com", 19, muted).apply {
            setPadding(0, dp(4), 0, dp(8))
        })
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
                    // A password's input type brings a typewriter face with it.
                    typeface = regular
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

    private fun font(weight: String): Typeface =
        Typeface.Builder(assets, "ui/BarlowSemiCondensed-$weight.ttf").build() ?: Typeface.DEFAULT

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
            textSize = if (compact) 18f else 21f
            typeface = strong
            includeFontPadding = false
            setAllCaps(false)
            setPadding(dp(if (compact) 9 else 17), 0, dp(if (compact) 9 else 17), 0)
            minWidth = dp(if (compact) 46 else 88)
            minimumWidth = minWidth
            minHeight = dp(52)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            background = focusSurface(primary)
            defaultFocusHighlightEnabled = false
            setTextColor(ColorStateList(
                arrayOf(intArrayOf(android.R.attr.state_focused), intArrayOf()), intArrayOf(ink, if (primary) black else ink),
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
            imageTintList = ColorStateList.valueOf(ink)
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
            addState(intArrayOf(android.R.attr.state_focused), surface(panel, 7, signal))
            addState(intArrayOf(), surface(panel, 7))
        }
    }

    private fun focusSurface(primary: Boolean): StateListDrawable = StateListDrawable().apply {
        addState(intArrayOf(android.R.attr.state_focused), surface(signal, 7))
        addState(intArrayOf(), surface(if (primary) ink else panel, 7))
    }

    private fun surface(color: Int, radius: Int, border: Int? = null) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(radius).toFloat()
        border?.let { setStroke(dp(3), it) }
    }

    private fun list(parent: LinearLayout): LinearLayout {
        val items = column().apply { setPadding(0, dp(14), dp(8), dp(8)) }
        val scroll = ScrollView(this).apply { isFillViewport = true; addView(items) }
        parent.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        return items
    }

    private fun column() = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    private fun row() = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }
    private fun itemParams(twoLines: Boolean = false) = LinearLayout.LayoutParams(-1, dp(if (twoLines) 66 else 55)).apply { topMargin = dp(7) }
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
