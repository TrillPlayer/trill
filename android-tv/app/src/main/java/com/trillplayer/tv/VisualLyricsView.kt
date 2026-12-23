package com.trillplayer.tv

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Typeface
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import android.view.View
import android.view.animation.LinearInterpolator

/** Songboard's four-row layout. Wrapped rows share a timestamp and highlight. */
internal class VisualLyricsView(context: Context, face: Typeface, private val ink: Int, private val accent: Int) : View(context) {
    private val scale = resources.displayMetrics.density
    private val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
        typeface = face
        textSize = 46 * scale
        setShadowLayer(5 * scale, 0f, 2 * scale, Color.BLACK)
    }
    private val pitch = paint.fontSpacing + 14 * scale
    private val baseline = -(paint.ascent() + paint.descent()) / 2
    private data class Row(val cue: Int, val text: String, val x: Float)
    private val rows = mutableListOf<Row>()
    private var first = IntArray(0)
    private var song = emptyList<TvLyricsView.Line>()
    private var active = -1
    private var previous = -1
    private val slide = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 176
        interpolator = LinearInterpolator()
        addUpdateListener { invalidate() }
    }

    fun follow(lines: List<TvLyricsView.Line>, elapsed: Long) {
        val next = lines.indexOfLast { it.startMs <= elapsed }
        if (song === lines && next == active) return
        slide.cancel()
        previous = active
        active = next
        if (lines !== song) {
            song = lines
            rebuild()
        } else if (previous >= 0 && next == previous + 1 && first.isNotEmpty() &&
            first[next] - first[previous] <= 3 && isShown
        ) {
            slide.start()
        }
        invalidate()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        if (w != oldw) rebuild()
    }

    private fun rebuild() {
        slide.cancel()
        rows.clear()
        if (width <= 0) {
            first = IntArray(0)
            return
        }
        first = IntArray(song.size + 1)
        song.forEachIndexed { index, line ->
            first[index] = rows.size
            for (text in wrap(line.text.trim())) {
                rows.add(Row(index, text, (width - paint.measureText(text)) / 2))
            }
        }
        first[song.size] = rows.size
    }

    private fun wrap(text: String): List<String> {
        if (paint.measureText(text) <= width) return listOf(text)
        val layout = StaticLayout.Builder.obtain(text, 0, text.length, paint, width)
            .setBreakStrategy(Layout.BREAK_STRATEGY_SIMPLE)
            .setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
            .build()
        val parts = MutableList(layout.lineCount) {
            text.substring(layout.getLineStart(it), layout.getLineEnd(it)).trim()
        }
        val last = parts.lastIndex
        if (last > 0 && ' ' !in parts[last]) {
            val before = parts[last - 1]
            val split = before.lastIndexOf(' ')
            if (split > 0) {
                val pair = before.substring(split + 1) + " " + parts[last]
                if (paint.measureText(pair) <= width) {
                    parts[last - 1] = before.substring(0, split).trimEnd()
                    parts[last] = pair
                }
            }
        }
        return parts
    }

    // Songboard's four-row font leaves one previous row above a one- or two-row cue.
    private fun top(cue: Int) = first[cue] - if (first[cue + 1] - first[cue] <= 2) 1 else 0

    override fun onDraw(canvas: Canvas) {
        if (active < 0 || rows.isEmpty()) return
        val end = top(active)
        val start = if (slide.isRunning) top(previous) else end
        val progress = if (slide.isRunning) slide.animatedFraction else 1f
        val highlight = if (progress < .5f) previous else active
        val offset = start + (end - start) * progress
        val centre = height / 2f
        canvas.clipRect(0f, centre - 2f * pitch, width.toFloat(), centre + 2f * pitch)
        for (i in maxOf(0, start)..minOf(rows.lastIndex, end + 3)) {
            val row = rows[i]
            paint.color = if (row.cue == highlight) accent else ink
            paint.alpha = if (row.cue == highlight) 255 else 175
            canvas.drawText(row.text, row.x, centre + (i - offset - 1.5f) * pitch + baseline, paint)
        }
    }
}
