@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package com.trillplayer.android

import android.content.Context
import android.media.AudioManager
import android.net.Uri
import android.os.Handler
import android.os.Looper
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.Player
import androidx.media3.exoplayer.ExoPlayer
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import okio.buffer
import okio.source
import org.json.JSONException
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.zip.ZipInputStream

/**
 * Trill without a server, for anyone deciding whether to set one up. The app
 * signs in to [SERVER], which isn't on any network: [TrillConnection] hands
 * its requests to a [DemoServer] on the phone. Its library is one file
 * fetched from Trill's website (android/demo makes it).
 */
internal object Demo {
    const val SERVER = "http://demo.trill.invalid"
    private const val PACK = "https://trillplayer.com/demo/${DemoServer.FORMAT}/trill-demo.zip"
    private const val LIMIT = 64L shl 20

    /** How much of the library has been fetched, as a percentage, while it is. */
    @Volatile var progress: Int? = null
        private set
    private var server: DemoServer? = null
    private val main = Handler(Looper.getMainLooper())

    private fun folder(context: Context) = File(context.filesDir, "demo")

    fun installed(context: Context) = File(folder(context), "library.json").isFile

    @Synchronized
    fun server(context: Context): DemoServer = server ?: try {
        if (!installed(context)) throw IOException("The demo isn’t on this phone")
        DemoServer(folder(context), TrillConnection(context.applicationContext).playerId, phonePlayerName(context)).also {
            it.onPlayer = ::onMain
            server = it
        }
    } catch (e: JSONException) {
        throw IOException("The demo is damaged. Leave it and try again.", e)
    }

    /** Fetch the library, unless it's here already. */
    @Synchronized
    fun install(context: Context) {
        if (installed(context)) return
        val archive = File(context.cacheDir, "trill-demo.zip")
        val unpacked = File(context.filesDir, "demo.new")
        try {
            progress = 0
            download(archive)
            unpacked.deleteRecursively()
            unpack(archive, unpacked)
            folder(context).deleteRecursively()
            if (!unpacked.renameTo(folder(context))) throw IOException("Couldn’t save the demo")
            server(context)
        } catch (e: IOException) {
            remove(context)
            throw e
        } finally {
            progress = null
            archive.delete()
            unpacked.deleteRecursively()
        }
    }

    @Synchronized
    fun remove(context: Context) {
        server = null
        folder(context).deleteRecursively()
    }

    private fun download(archive: File) {
        val request = Request.Builder().url(PACK).header("User-Agent", "Trill Android").build()
        try {
            OkHttpClient().newCall(request).execute().use { response ->
                val body = response.body
                if (!response.isSuccessful || body == null) throw IOException("The demo isn’t available right now (HTTP ${response.code})")
                val length = body.contentLength()
                var done = 0L
                archive.outputStream().use { output ->
                    val buffer = ByteArray(64 * 1024)
                    val input = body.byteStream()
                    while (true) {
                        val count = input.read(buffer)
                        if (count < 0) break
                        done += count
                        if (done > LIMIT) throw IOException("The demo is too big")
                        output.write(buffer, 0, count)
                        if (length > 0) progress = (done * 100 / length).toInt()
                    }
                }
            }
        } catch (e: java.net.UnknownHostException) {
            throw IOException("Can’t reach trillplayer.com. Check this phone’s internet connection.", e)
        }
    }

    private fun unpack(archive: File, into: File) {
        if (!into.mkdirs()) throw IOException("Couldn’t save the demo")
        var left = LIMIT
        ZipInputStream(archive.inputStream().buffered()).use { zip ->
            while (true) {
                val entry = zip.nextEntry ?: break
                // The pack is flat, so a name with a folder in it isn't ours.
                if (entry.isDirectory || File(entry.name).name != entry.name || entry.name.startsWith(".")) throw IOException("The demo is damaged")
                File(into, entry.name).outputStream().use { output ->
                    val buffer = ByteArray(64 * 1024)
                    while (true) {
                        val count = zip.read(buffer)
                        if (count < 0) break
                        left -= count
                        if (left < 0) throw IOException("The demo is too big")
                        output.write(buffer, 0, count)
                    }
                }
            }
        }
    }

    /** What a server would have said. */
    fun answer(context: Context, path: String, method: String, body: RequestBody?): Response {
        val server = server(context)
        val request = Request.Builder().url(SERVER + path).build()
        val response = Response.Builder().request(request).protocol(Protocol.HTTP_1_1).message("Demo")
        if (request.url.encodedPath == "/events") {
            val events = server.Events(request.url.queryParameter("tags").orEmpty())
            return response.code(200).body(EventStream(events::next).source().buffer()
                .asResponseBody("text/event-stream".toMediaType())).build()
        }
        val sent = Buffer().also { body?.writeTo(it) }.readUtf8()
        val reply = server.answer(method, path, sent)
        reply.revision?.let { response.header("ETag", it) }
        val type = reply.type.toMediaType()
        return response.code(reply.status).body(reply.file?.let { it.source().buffer().asResponseBody(type, it.length()) }
            ?: reply.body.toResponseBody(type)).build()
    }

    /** The phone's player belongs to the main thread. */
    private fun onMain(block: () -> Any?): Any? {
        if (Looper.myLooper() == main.looper) return block()
        val task = FutureTask(block)
        main.post(task)
        return try {
            task.get()
        } catch (e: ExecutionException) {
            throw e.cause ?: e
        }
    }

    private class EventStream(private val next: () -> ByteArray) : InputStream() {
        private var data = ByteArray(0)
        private var at = 0

        override fun read(): Int {
            val one = ByteArray(1)
            return if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xff
        }

        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (length == 0) return 0
            if (at == data.size) {
                data = try { next() } catch (e: InterruptedException) { throw IOException(e) }
                at = 0
            }
            val count = minOf(length, data.size - at)
            data.copyInto(buffer, offset, at, at + count)
            at += count
            return count
        }
    }
}

/** The demo's queue and playback, on the player that also plays downloads. */
internal class DemoPlayback(context: Context, private val server: DemoServer, private val player: ExoPlayer) : DemoPlayer {
    private val audio = context.getSystemService(AudioManager::class.java)
    private val loudest = audio.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
    private val timer = Handler(Looper.getMainLooper())
    private val listener = object : Player.Listener {
        override fun onEvents(player: Player, events: Player.Events) = server.changed()
        override fun onIsPlayingChanged(isPlaying: Boolean) = server.remember()
        override fun onPositionDiscontinuity(old: Player.PositionInfo, new: Player.PositionInfo, reason: Int) = server.remember()
    }

    init {
        player.addListener(listener)
        server.player = this
        server.onSleep = { seconds ->
            timer.removeCallbacksAndMessages(null)
            if (seconds > 0) timer.postDelayed(::pause, seconds * 1000L)
        }
        server.changed()
    }

    fun release() {
        server.remember()
        timer.removeCallbacksAndMessages(null)
        player.removeListener(listener)
        server.player = null
        server.changed()
        player.repeatMode = Player.REPEAT_MODE_OFF
        player.stop()
        player.clearMediaItems()
    }

    fun remember() = server.remember()
    val spoken get() = queue.getOrNull(index)?.let { server.isBook(it.first) } == true

    override val queue get() = List(player.mediaItemCount) { i ->
        player.getMediaItemAt(i).let { it.mediaId.toInt() to it.localConfiguration?.tag as String }
    }
    override val index get() = player.currentMediaItemIndex
    override val position get() = player.currentPosition.coerceAtLeast(0)
    override val playing get() = player.playWhenReady && !ended
    override val ended get() = player.playbackState == Player.STATE_ENDED
    // Trill counts these the same way: off, one, all.
    override var repeat by player::repeatMode
    override var volume
        get() = audio.getStreamVolume(AudioManager.STREAM_MUSIC) * 100 / loudest
        set(value) = audio.setStreamVolume(AudioManager.STREAM_MUSIC, (value * loudest + 50) / 100, 0)

    override fun load(items: List<Pair<Int, String>>, index: Int, position: Long) {
        player.setMediaItems(items.map(::item), index, position)
        player.prepare()
    }

    override fun add(at: Int, items: List<Pair<Int, String>>) = player.addMediaItems(at, items.map(::item))
    override fun remove(at: Int) = player.removeMediaItem(at)
    override fun move(from: Int, to: Int) = player.moveMediaItem(from, to)
    override fun pause() = player.pause()
    override fun seek(index: Int, position: Long) = player.seekTo(index, position)
    override fun play() {
        if (player.playbackState == Player.STATE_IDLE) player.prepare()
        player.play()
    }

    private fun item(entry: Pair<Int, String>): MediaItem {
        val track = server.track(entry.first)
        val book = server.isBook(entry.first)
        return MediaItem.Builder().setMediaId("${entry.first}").setTag(entry.second)
            .setUri(Uri.fromFile(server.file(entry.first))).setMimeType(MimeTypes.AUDIO_OGG)
            .setMediaMetadata(MediaMetadata.Builder().setTitle(track.getString("title")).setArtist(track.getString("artist"))
                .setAlbumTitle(track.getString("album")).setArtworkUri(Uri.fromFile(server.cover(entry.first)))
                .setDurationMs((track.getDouble("duration") * 1000).toLong())
                .setMediaType(if (book) MediaMetadata.MEDIA_TYPE_AUDIO_BOOK_CHAPTER else MediaMetadata.MEDIA_TYPE_MUSIC).build())
            .build()
    }
}
