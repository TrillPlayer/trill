package com.trillplayer.tv

import android.animation.TimeInterpolator
import android.animation.ValueAnimator
import android.content.Context
import android.view.View
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.roundToLong

/** Credits wrap naturally. Show at most two lines and reveal the rest vertically. */
internal class TvCreditsView(context: Context, private val label: TextView) : ScrollView(context) {
    private var scroller: ValueAnimator? = null
    private var lastTravel = -1

    init {
        isFocusable = false
        isVerticalScrollBarEnabled = false
        overScrollMode = View.OVER_SCROLL_NEVER
        addView(label, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT))
    }

    fun show(value: String) {
        if (label.text.contentEquals(value)) return
        stopScroll()
        label.text = value
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        label.measure(widthMeasureSpec, MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED))
        val visibleHeight = minOf(label.measuredHeight, label.lineHeight * 2)
        super.onMeasure(widthMeasureSpec, MeasureSpec.makeMeasureSpec(visibleHeight, MeasureSpec.EXACTLY))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val travel = (label.height - height).coerceAtLeast(0)
        if (travel == lastTravel || !isAttachedToWindow) return
        stopScroll()
        lastTravel = travel
        if (travel == 0) return
        val movementMs = (1000.0 * travel / (24.0 * resources.displayMetrics.density)).roundToLong()
        val totalMs = 2_800L + movementMs
        val rest = 1_400f / totalMs
        scroller = ValueAnimator.ofInt(0, travel).apply {
            duration = totalMs
            repeatCount = ValueAnimator.INFINITE
            repeatMode = ValueAnimator.REVERSE
            interpolator = TimeInterpolator { fraction -> ((fraction - rest) / (1 - 2 * rest)).coerceIn(0f, 1f) }
            addUpdateListener { view -> scrollTo(0, view.animatedValue as Int) }
            start()
        }
    }

    override fun onDetachedFromWindow() {
        stopScroll()
        super.onDetachedFromWindow()
    }

    private fun stopScroll() {
        scroller?.cancel()
        scroller = null
        lastTravel = -1
        scrollTo(0, 0)
    }
}
