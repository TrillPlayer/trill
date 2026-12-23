package com.trillplayer.tv

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Shader
import android.graphics.Typeface
import android.os.SystemClock
import android.text.TextPaint
import android.text.TextUtils
import android.util.LruCache
import android.view.KeyEvent
import android.view.View
import android.view.animation.DecelerateInterpolator
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.min
import kotlin.math.roundToInt

/** How far the shade behind the chosen album's name reaches up over the covers. */
private const val SHADE = 140

/** A moving window onto a two-dimensional field of random albums. */
internal class TvAlbumGrid(
    context: Context,
    private val scope: CoroutineScope,
    font: Typeface,
    private val albums: suspend () -> List<Album>,
    private val artwork: suspend (String) -> Bitmap?,
    private val open: (Album) -> Unit,
) : View(context) {
    data class Album(val id: Long, val title: String, val artist: String, val cover: String)
    private data class Cell(val x: Int, val y: Int)

    private val background = Color.rgb(10, 13, 12)
    private val placeholder = Color.rgb(38, 43, 40)
    private val signal = Color.rgb(200, 30, 14)
    private val ink = Color.rgb(243, 246, 244)
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val label = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
        color = ink
        textAlign = Paint.Align.CENTER
        typeface = font
    }
    private val rect = RectF()
    private val density = resources.displayMetrics.density
    private val covers = object : LruCache<String, Bitmap>(32 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap) = value.allocationByteCount
    }
    private val unavailable = LruCache<String, Boolean>(256)
    private val loadingArt = mutableMapOf<String, Job>()
    private val cells = mutableMapOf<Cell, Album>()
    private val picks = ArrayDeque<Album>()
    private var sample = emptyList<Album>()
    private var center = Cell(0, 0)
    private var wanted = emptyList<Cell>()
    private var request: Job? = null
    private var restingTitle = ""
    private var restingArtist = ""
    private var message = "Loading random albums…"
    private var lastStep = Long.MIN_VALUE / 2
    private var glow: LinearGradient? = null
    private var slide: ValueAnimator? = null
    private var travelX = 0f
    private var travelY = 0f
    private var closed = false

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        isClickable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        setBackgroundColor(background)
        contentDescription = "Random album grid"
    }

    val selectedAlbum: Album? get() = cells[center]

    fun start() = refresh()

    fun close() {
        closed = true
        slide?.cancel()
        request?.cancel()
        loadingArt.values.toList().forEach { it.cancel() }
        covers.evictAll()
    }

    private fun Cell.distance() = abs(x - center.x) + abs(y - center.y)
    private fun Cell.visible() = abs(x - center.x) <= 3 && abs(y - center.y) <= 2

    private fun refresh() {
        wanted = ((center.y - 3)..(center.y + 3)).flatMap { y ->
            ((center.x - 4)..(center.x + 4)).map { x -> Cell(x, y) }
        }.sortedWith(compareBy<Cell> { !it.visible() }.thenBy { it.distance() })
        if (cells.size > 300) {
            cells.keys.filter { it !in wanted }.sortedByDescending { it.distance() }
                .take(cells.size - 240).forEach(cells::remove)
        }
        assignPicks()
        refill()
    }

    private fun assignPicks() {
        if (sample.isNotEmpty()) {
            val inWindow = wanted.mapNotNull { cells[it]?.id }.toMutableSet()
            for (cell in wanted) {
                if (cell in cells) continue
                val fresh = picks.indexOfFirst { it.id !in inWindow }
                val album = if (fresh >= 0) picks.removeAt(fresh)
                    else sample.filter { it.id !in inWindow }.randomOrNull()
                        ?: picks.removeFirstOrNull() ?: sample.random()
                cells[cell] = album
                inWindow += album.id
            }
        }
        updateLabel()
        pumpArt()
        invalidate()
    }

    private fun refill() {
        if (closed || request?.isActive == true || picks.size >= 48) return
        request = scope.launch {
            try {
                val reply = albums()
                if (closed) return@launch
                if (reply.isEmpty() && sample.isEmpty()) message = "No albums to browse"
                if (reply.isNotEmpty()) {
                    sample = reply
                    val known = picks.map { it.id }.toMutableSet()
                    reply.filter { known.add(it.id) }.forEach { picks.addLast(it) }
                    assignPicks()
                }
            } catch (error: Exception) {
                if (error is CancellationException) throw error
                if (sample.isEmpty()) message = "Couldn't load albums. Press OK to retry."
            }
            updateLabel()
            invalidate()
        }
    }

    private fun pumpArt() {
        if (closed) return
        for (cell in wanted) {
            if (loadingArt.size >= 4) return
            val key = cells[cell]?.cover.orEmpty()
            if (key.isEmpty() || key in loadingArt || covers.get(key) != null || unavailable.get(key) != null) continue
            // All callbacks return to the main thread. Post before starting work so each slot
            // has a job even when the bitmap is already in the HTTP cache.
            val job = scope.launch(start = kotlinx.coroutines.CoroutineStart.LAZY) {
                try {
                    val image = artwork(key)
                    if (closed) return@launch
                    if (image != null) covers.put(key, image) else unavailable.put(key, true)
                    invalidate()
                } catch (error: Exception) {
                    if (error is CancellationException) throw error
                    unavailable.put(key, true)
                } finally {
                    loadingArt.remove(key)
                    pumpArt()
                }
            }
            loadingArt[key] = job
            job.start()
        }
    }

    private fun updateLabel() {
        val album = cells[center]
        restingTitle = album?.title ?: message
        restingArtist = album?.artist.orEmpty()
        contentDescription = listOf("Random album grid", restingTitle, restingArtist)
            .filter(String::isNotEmpty).joinToString(", ")
    }

    fun key(event: KeyEvent): Boolean {
        val movement = when (event.keyCode) {
            KeyEvent.KEYCODE_DPAD_LEFT -> Cell(-1, 0)
            KeyEvent.KEYCODE_DPAD_RIGHT -> Cell(1, 0)
            KeyEvent.KEYCODE_DPAD_UP -> Cell(0, -1)
            KeyEvent.KEYCODE_DPAD_DOWN -> Cell(0, 1)
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> {
                if (event.action == KeyEvent.ACTION_UP && !event.isCanceled) performClick()
                return true
            }
            else -> return false
        }
        if (event.action == KeyEvent.ACTION_DOWN) {
            val now = SystemClock.uptimeMillis()
            if (event.repeatCount == 0 || now - lastStep >= 110L) {
                lastStep = now
                if (sample.isEmpty()) refill() else move(movement.x, movement.y)
            }
        }
        return true
    }

    override fun performClick(): Boolean {
        super.performClick()
        cells[center]?.let(open) ?: refill()
        return true
    }

    private fun move(dx: Int, dy: Int) {
        slide?.cancel()
        center = Cell(center.x + dx, center.y + dy)
        val x = travelX + dx
        val y = travelY + dy
        travelX = x
        travelY = y
        refresh()
        slide = ValueAnimator.ofFloat(1f, 0f).apply {
            duration = 150
            interpolator = DecelerateInterpolator()
            addUpdateListener {
                val fraction = it.animatedValue as Float
                travelX = x * fraction
                travelY = y * fraction
                invalidate()
            }
            start()
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        glow = if (h > 0) LinearGradient(0f, h - SHADE * density, 0f, h.toFloat(),
            intArrayOf(Color.TRANSPARENT, Color.argb(225, 10, 13, 12), background), floatArrayOf(0f, .5f, 1f),
            Shader.TileMode.CLAMP) else null
    }

    override fun onDraw(canvas: Canvas) {
        val cover = min(width / 5.88f, height / 3.38f)
        if (cover <= 0) return
        val half = cover / 2
        val midX = width / 2f
        val midY = height / 2f
        val moving = travelX != 0f || travelY != 0f
        val left = midX - half + travelX * cover
        val top = midY - half + travelY * cover
        canvas.save()
        canvas.rotate(-2f, midX, midY)
        for (cell in wanted) {
            if (!moving && !cell.visible()) continue
            val col = cell.x - center.x
            val row = cell.y - center.y
            // Round shared tile edges to the same pixels to keep the artwork flush.
            rect.set(
                (left + col * cover).roundToInt().toFloat(), (top + row * cover).roundToInt().toFloat(),
                (left + (col + 1) * cover).roundToInt().toFloat(), (top + (row + 1) * cover).roundToInt().toFloat(),
            )
            if (canvas.quickReject(rect, Canvas.EdgeType.AA)) continue
            val album = cells[cell]
            val art = album?.cover?.let(covers::get)
            if (art == null) {
                paint.color = placeholder
                canvas.drawRect(rect, paint)
                if (album != null) {
                    label.textSize = 14 * density
                    val title = TextUtils.ellipsize(album.title, label, cover - 14 * density, TextUtils.TruncateAt.END)
                    canvas.drawText(title, 0, title.length, rect.centerX(), rect.centerY() - (label.ascent() + label.descent()) / 2, label)
                }
            } else canvas.drawBitmap(art, null, rect, paint)
        }
        if (cells[center] != null) {
            rect.set(midX - half, midY - half, midX + half, midY + half)
            paint.color = signal
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = 5 * density
            canvas.drawRect(rect, paint)
            paint.style = Paint.Style.FILL
        }

        canvas.restore()

        paint.shader = glow
        canvas.drawRect(0f, height - SHADE * density, width.toFloat(), height.toFloat(), paint)
        paint.shader = null
        label.textSize = 29 * density
        val title = TextUtils.ellipsize(restingTitle, label, width * .83f, TextUtils.TruncateAt.END)
        canvas.drawText(title, 0, title.length, midX, height - (if (restingArtist.isBlank()) 24 else 41) * density, label)
        if (restingArtist.isNotBlank()) {
            label.textSize = 18 * density
            val artist = TextUtils.ellipsize(restingArtist, label, width * .83f, TextUtils.TruncateAt.END)
            canvas.drawText(artist, 0, artist.length, midX, height - 17 * density, label)
        }
    }
}
