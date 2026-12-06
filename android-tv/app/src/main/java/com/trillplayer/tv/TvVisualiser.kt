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
    private val presets: Int = context.assets.open("milkdrop/index.txt").bufferedReader().useLines { it.count() }
    private val samples = FloatArray(4096 * 2)
    private var handle = 0L
    private var lastFrame = 0L
    private var first = true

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
                // 30 frames a second is smooth enough and halves the work.
                val wait = 33 - (SystemClock.uptimeMillis() - lastFrame)
                if (wait > 0) SystemClock.sleep(wait)
                lastFrame = SystemClock.uptimeMillis()
                val frames = player.tapRead(samples)
                if (Milkdrop.render(handle, samples, frames)) nextPreset()
            }
        })
        renderMode = RENDERMODE_CONTINUOUSLY
        player.tap(true)
    }

    private fun nextPreset() {
        val index = Random.nextInt(presets)
        val preset = runCatching {
            context.assets.open("milkdrop/$index.milk").bufferedReader().use { it.readText() }
        }.getOrElse {
            Log.w("TrillTv", "Couldn't read MilkDrop preset $index", it)
            return
        }
        Milkdrop.load(handle, preset, smooth = !first)
        first = false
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
