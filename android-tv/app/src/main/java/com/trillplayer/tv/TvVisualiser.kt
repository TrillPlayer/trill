package com.trillplayer.tv

import android.annotation.SuppressLint
import android.content.Context
import android.opengl.GLES30
import android.opengl.GLSurfaceView
import android.os.SystemClock
import android.util.Log
import com.trillplayer.android.RustLibrary
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10
import kotlin.random.Random

/** projectM, the MilkDrop engine, through Trill's JNI wrapper. Call only on the GL thread. */
internal object Milkdrop {
    init {
        System.loadLibrary("projectM-4")
        System.loadLibrary("trill_milkdrop")
    }

    @JvmStatic external fun create(width: Int, height: Int): Long
    @JvmStatic external fun resize(handle: Long, width: Int, height: Int)
    @JvmStatic external fun load(handle: Long, preset: String, smooth: Boolean)
    /** Feed stereo frames, draw, and say whether projectM wants the next preset. */
    @JvmStatic external fun render(handle: Long, samples: FloatArray, frames: Int): Boolean
    @JvmStatic external fun destroy(handle: Long)
}

/**
 * MilkDrop visualisations of what this TV is playing, drawn behind the player.
 * Samples come straight from Trill's player; presets are bundled assets.
 */
@SuppressLint("ViewConstructor")
internal class TvVisualiser(context: Context) : GLSurfaceView(context) {
    private val player = RustLibrary()
    private val names: List<String> = context.assets.open("milkdrop/index.txt").bufferedReader().readLines()
    private val prefs = context.getSharedPreferences("milkdrop", Context.MODE_PRIVATE)
    /** Presets that ran too slowly on this TV, by name; they're never picked again. */
    private val slow: MutableSet<String> = prefs.getStringSet("slow", emptySet()).orEmpty().toMutableSet()
    private val samples = FloatArray(4096 * 2)
    private var handle = 0L
    private var lastFrame = 0L
    private var first = true
    private var current = -1
    private var loadedAt = 0L
    private var workTotal = 0L
    private var workFrames = 0
    private var measured = false

    init {
        setEGLContextClientVersion(3)
        // Render at 720p and let the display scale it: plenty for MilkDrop, easier on the GPU.
        holder.setFixedSize(1280, 720)
        setRenderer(object : Renderer {
            override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) {
                // A new context: anything from an old one is already gone.
                handle = 0L
                first = true
            }

            override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
                GLES30.glViewport(0, 0, width, height)
                if (handle == 0L) handle = Milkdrop.create(width, height) else Milkdrop.resize(handle, width, height)
            }

            override fun onDrawFrame(gl: GL10?) {
                if (handle == 0L) return
                // 30 frames a second is smooth enough and halves the work. `work` is
                // the last frame's drawing and swap, without the wait.
                val start = SystemClock.uptimeMillis()
                val work = start - lastFrame
                val wait = FRAME_MS - work
                if (wait > 0) SystemClock.sleep(wait)
                lastFrame = SystemClock.uptimeMillis()
                measure(lastFrame, work.coerceAtLeast(0))
                val frames = player.tapRead(samples)
                if (Milkdrop.render(handle, samples, frames)) nextPreset()
            }
        })
        renderMode = RENDERMODE_CONTINUOUSLY
        player.tap(true)
    }

    /**
     * Time each preset once its blend has finished, before the 30-second change:
     * one that can't hold 18 frames a second is skipped and remembered as slow.
     * `work` is the time since the last frame, so it includes waiting on the GPU.
     */
    private fun measure(now: Long, work: Long) {
        if (current < 0 || measured) return
        val age = now - loadedAt
        if (age < MEASURE_FROM_MS) return
        workTotal += work
        workFrames++
        if (age < MEASURE_UNTIL_MS) return
        measured = true
        val average = workTotal.toDouble() / workFrames
        val fps = 1000 / average.coerceAtLeast(FRAME_MS.toDouble())
        val name = names[current]
        Log.i("TrillTv", "MilkDrop %.1f fps: %s".format(fps, name))
        if (fps < SLOW_FPS) {
            slow += name
            prefs.edit().putStringSet("slow", slow.toSet()).apply()
            nextPreset()
        }
    }

    private fun nextPreset() {
        var index = Random.nextInt(names.size)
        repeat(50) { if (names[index] in slow) index = Random.nextInt(names.size) }
        val preset = runCatching {
            context.assets.open("milkdrop/$index.milk").bufferedReader().use { it.readText() }
        }.getOrElse {
            Log.w("TrillTv", "Couldn't read MilkDrop preset $index", it)
            return
        }
        Milkdrop.load(handle, preset, smooth = !first)
        first = false
        current = index
        loadedAt = SystemClock.uptimeMillis()
        workTotal = 0
        workFrames = 0
        measured = false
    }

    private companion object {
        const val FRAME_MS = 33L
        const val SLOW_FPS = 18.0
        const val MEASURE_FROM_MS = 3_000L
        const val MEASURE_UNTIL_MS = 6_000L
    }

    /** Free projectM on the GL thread, then stop rendering. */
    fun release() {
        player.tap(false)
        queueEvent {
            if (handle != 0L) Milkdrop.destroy(handle)
            handle = 0L
        }
        onPause()
    }
}
