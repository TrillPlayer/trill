package com.trillplayer.tv

import android.content.Context
import android.graphics.Typeface
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.text.HtmlCompat
import androidx.core.view.doOnLayout
import org.json.JSONObject
import kotlin.math.abs
import kotlin.math.roundToInt

/** Displays one song's lyrics and keeps the current line in view. */
internal class TvLyricsView(
    context: Context,
    private val face: Typeface,
    private val ink: Int,
    private val muted: Int,
    private val accent: Int,
) : ScrollView(context) {
    private data class Line(val startMs: Long, val text: String)

    private val lines = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    private var timestamps = emptyList<Long>()
    private var active = -1

    init {
        addView(lines)
        isVerticalScrollBarEnabled = false
        isVerticalFadingEdgeEnabled = true
        setFadingEdgeLength(dp(14))
        isFocusable = false
    }

    fun message(message: String?) {
        clear()
        if (message != null) lines.addView(label(message, 20f, muted))
        visibility = if (message == null) View.GONE else View.VISIBLE
    }

    fun show(data: JSONObject?) {
        val synced = data?.optJSONArray("synced")
        val timed = (0 until (synced?.length() ?: 0)).mapNotNull { index ->
            val line = synced?.optJSONObject(index) ?: return@mapNotNull null
            val at = line.optLong("ms", -1)
            if (at < 0) null else Line(at, line.optString("text").ifBlank { "♪" })
        }.sortedBy { it.startMs }
        val plain = data?.optString("plain").orEmpty().trim()
        if (timed.isEmpty() && plain.isEmpty()) {
            message("No lyrics available")
            return
        }
        clear()
        visibility = View.VISIBLE
        if (timed.isEmpty()) {
            isFocusable = true
            isVerticalScrollBarEnabled = true
            lines.addView(label("Unsynced lyrics", 17f, muted))
            lines.addView(label(plain, 26f, ink).apply { setLineSpacing(dp(6).toFloat(), 1f) })
        } else {
            timestamps = timed.map { it.startMs }
            timed.forEach { lines.addView(label(it.text, 28f, ink)) }
            padLastLine()
        }
    }

    /** An episode's notes (often HTML), as plain paragraphs to scroll through. */
    fun notes(raw: String) {
        val text = if (Regex("<[a-zA-Z!/]").containsMatchIn(raw)) {
            HtmlCompat.fromHtml(raw, HtmlCompat.FROM_HTML_MODE_LEGACY).toString()
        } else raw
        val paragraphs = text.replace(Regex("[ \t]+\n"), "\n").split(Regex("\n{2,}")).map(String::trim).filter(String::isNotEmpty)
        if (paragraphs.isEmpty()) {
            message("No notes for this episode")
            return
        }
        clear()
        visibility = View.VISIBLE
        isFocusable = true
        isVerticalScrollBarEnabled = true
        paragraphs.forEach { lines.addView(label(it, 24f, ink).apply { setLineSpacing(dp(5).toFloat(), 1f); setPadding(0, dp(4), 0, dp(16)) }) }
    }

    fun follow(positionMs: Long) {
        if (timestamps.isEmpty()) return
        val next = timestamps.indexOfLast { it <= positionMs }
        if (next == active) return
        val smooth = active >= 0 && abs(next - active) <= 2
        active = next
        val cue = timestamps.getOrNull(next)
        timestamps.forEachIndexed { index, at ->
            (lines.getChildAt(index) as TextView).setTextColor(
                when {
                    cue != null && at == cue -> accent
                    index < next -> muted
                    else -> ink
                },
            )
        }
        val line = lines.getChildAt(next)
        if (line == null) {
            scrollTo(0, 0)
            return
        }
        line.doOnLayout {
            if (next != active || line.parent != lines) return@doOnLayout
            val y = (line.top + line.height / 2 - height * 2 / 5).coerceAtLeast(0)
            if (smooth) smoothScrollTo(0, y) else scrollTo(0, y)
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        padLastLine()
    }

    private fun padLastLine() {
        lines.setPadding(0, dp(8), dp(10), if (timestamps.isEmpty()) dp(10) else height * 3 / 5)
    }

    private fun clear() {
        timestamps = emptyList()
        active = -1
        lines.removeAllViews()
        scrollTo(0, 0)
        isFocusable = false
        isVerticalScrollBarEnabled = false
        padLastLine()
    }

    private fun label(value: String, size: Float, color: Int) = TextView(context).apply {
        text = value
        textSize = size
        typeface = face
        setTextColor(color)
        includeFontPadding = false
        setPadding(0, dp(4), 0, dp(7))
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()
}
