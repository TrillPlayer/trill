package com.trillplayer.tv

import android.animation.ObjectAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.widget.ImageView
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.text.HtmlCompat
import androidx.core.view.doOnLayout
import org.json.JSONObject
import kotlin.math.abs
import kotlin.math.roundToInt

/** Lines already sung fall back, and the ones to come wait a little brighter. */
private val SUNG = Color.rgb(126, 135, 131)
private val TO_COME = Color.rgb(169, 177, 173)

/** Displays one song's lyrics and keeps the current line in view. */
internal class TvLyricsView(
    context: Context,
    private val face: Typeface,
    private val timedFace: Typeface,
    private val ink: Int,
    private val muted: Int,
    private val accent: Int,
) : ScrollView(context) {
    data class Line(val startMs: Long, val text: String)
    var timed = emptyList<Line>()
        private set

    private val lines = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    private var timestamps = emptyList<Long>()
    private var active = -1
    private var glide: ObjectAnimator? = null
    /** A tour stop is showing: it scrolls through with the song until someone scrolls it themselves. */
    private var touring = false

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
        val parsed = (0 until (synced?.length() ?: 0)).mapNotNull { index ->
            val line = synced?.optJSONObject(index) ?: return@mapNotNull null
            val at = line.optLong("ms", -1)
            if (at < 0) null else Line(at, line.optString("text").ifBlank { "♪" })
        }.sortedBy { it.startMs }
        val plain = data?.optString("plain").orEmpty().trim()
        if (parsed.isEmpty() && plain.isEmpty()) {
            message("No lyrics available")
            return
        }
        clear()
        visibility = View.VISIBLE
        timed = parsed
        if (timed.isEmpty()) {
            isFocusable = true
            isVerticalScrollBarEnabled = true
            lines.addView(label("Unsynced lyrics", 17f, muted))
            lines.addView(label(plain, 26f, ink).apply { setLineSpacing(dp(6).toFloat(), 1f) })
        } else {
            timestamps = timed.map { it.startMs }
            timed.forEach { lines.addView(label(it.text, 35f, TO_COME).apply { typeface = timedFace }) }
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

    /** A stop on a tour (from /api/tours/now), shown in place of the lyrics:
     *  the tour and where we are, the story, its quote and photos, and what's next. */
    fun tour(data: JSONObject, image: (String, (Bitmap) -> Unit) -> Unit) {
        val stop = data.optJSONObject("stop") ?: return message(null)
        clear()
        visibility = View.VISIBLE
        isFocusable = true
        isVerticalScrollBarEnabled = true
        touring = true
        val info = data.optJSONObject("tour")
        lines.addView(label("${info?.optString("title")} tour  ·  ${data.optInt("position")} of ${info?.optInt("queued")}", 17f, accent))
        paragraphs(stop.optString("intro"), 21f, muted)
        lines.addView(label(stop.optString("title"), 34f, ink).apply { setPadding(0, dp(8), 0, dp(6)) })
        val song = stop.optJSONObject("song")
        if (stop.optBoolean("detour") && song != null) {
            lines.addView(label("A detour: ${song.optString("title")}, by ${song.optString("artist")}", 18f, muted))
        }
        val images = (0 until (stop.optJSONArray("images")?.length() ?: 0)).mapNotNull { stop.optJSONArray("images")?.optJSONObject(it) }
        images.firstOrNull()?.let { figure(it, image) }
        paragraphs(stop.optString("text"), 24f, ink)
        stop.optJSONObject("quote")?.let { quote ->
            lines.addView(label("“${quote.optString("text")}”", 24f, accent).apply { setTypeface(face, Typeface.ITALIC) })
            quote.optString("by").takeIf(String::isNotBlank)?.let { lines.addView(label("— $it", 18f, muted)) }
        }
        images.drop(1).forEach { figure(it, image) }
        stop.optString("outro").takeIf(String::isNotBlank)?.let {
            lines.addView(label("To finish", 26f, ink).apply { setPadding(0, dp(18), 0, dp(6)) })
            paragraphs(it, 22f, ink)
        }
        data.optJSONObject("next")?.let { next ->
            lines.addView(label("Next: ${next.optString("title")}", 19f, muted).apply { setPadding(0, dp(18), 0, dp(10)) })
        }
    }

    private fun paragraphs(text: String, size: Float, color: Int) {
        text.split(Regex("\n{2,}")).map(String::trim).filter(String::isNotEmpty).forEach {
            lines.addView(label(it, size, color).apply { setLineSpacing(dp(5).toFloat(), 1f); setPadding(0, dp(4), 0, dp(14)) })
        }
    }

    private fun figure(im: JSONObject, image: (String, (Bitmap) -> Unit) -> Unit) {
        val picture = ImageView(context).apply {
            adjustViewBounds = true
            scaleType = ImageView.ScaleType.FIT_START
            maxHeight = dp(330)
            maxWidth = dp(900)
        }
        lines.addView(picture, LinearLayout.LayoutParams(-2, -2).apply { topMargin = dp(8) })
        image(im.optString("url")) { bitmap -> if (picture.parent === lines) picture.setImageBitmap(bitmap) }
        im.optString("caption").takeIf(String::isNotBlank)?.let { lines.addView(label(it, 17f, muted).apply { setPadding(0, dp(6), 0, 0) }) }
        val credit = listOf(im.optString("credit"), im.optString("licence")).filter(String::isNotBlank).joinToString(", ")
        if (credit.isNotBlank()) lines.addView(label("Photo: $credit", 14f, muted).apply { setPadding(0, dp(2), 0, dp(14)) })
    }

    fun follow(positionMs: Long, durationMs: Long = 0) {
        if (touring) {
            // Like a slow autocue: the top for the first moments, the end near the song's end.
            if (hasFocus() || durationMs <= 0) return
            val story = lines.height - height
            if (story <= 0) return
            val through = ((positionMs.toDouble() / durationMs - .1) / .8).coerceIn(0.0, 1.0)
            move((story * through).roundToInt())
            return
        }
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
                    index < next -> SUNG
                    else -> TO_COME
                },
            )
        }
        val line = lines.getChildAt(next)
        if (line == null) {
            move(0)
            return
        }
        line.doOnLayout {
            if (next != active || line.parent != lines) return@doOnLayout
            val y = (line.top + line.height / 2 - height * 2 / 5).coerceAtLeast(0)
            move(y, smooth)
        }
    }

    /** Not smoothScrollTo: after a jump, a ScrollView finishes the scroll it was
     *  in the middle of, and leaves the words in the wrong place. */
    private fun move(y: Int, smooth: Boolean = false) {
        glide?.cancel()
        glide = null
        if (smooth) glide = ObjectAnimator.ofInt(this, "scrollY", y).apply { duration = 250; start() } else scrollTo(0, y)
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        padLastLine()
    }

    private fun padLastLine() {
        lines.setPadding(0, dp(8), dp(10), if (timestamps.isEmpty()) dp(10) else height * 3 / 5)
    }

    private fun clear() {
        timed = emptyList()
        touring = false
        timestamps = emptyList()
        active = -1
        lines.removeAllViews()
        move(0)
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
