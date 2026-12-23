package com.trillplayer.android

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.UUID

/** What the demo needs from the phone's own player, which also holds the queue. */
internal interface DemoPlayer {
    /** The queue: each item's track and how it got there (its `queue_role`). */
    val queue: List<Pair<Int, String>>
    val index: Int
    val position: Long
    val playing: Boolean
    val ended: Boolean
    var repeat: Int
    var volume: Int
    fun load(items: List<Pair<Int, String>>, index: Int, position: Long)
    fun add(at: Int, items: List<Pair<Int, String>>)
    fun remove(at: Int)
    fun move(from: Int, to: Int)
    fun play()
    fun pause()
    fun seek(index: Int, position: Long)
}

/**
 * Trying Trill without a server: this answers the app's requests in one's
 * place. The content pack holds a small library and a real Trill's answers
 * about it (android/demo/make-pack.py), so only what changes with use is
 * worked out here: filters, the queue, favourites and places in books.
 */
internal class DemoServer(private val folder: File, private val playerId: String, private val playerName: String) {
    class Reply(val status: Int, val type: String, val body: ByteArray, val file: File? = null, val revision: String? = null)

    /** The phone's player, once it's ready. Commands come through [onPlayer]. */
    @Volatile var player: DemoPlayer? = null
    @Volatile var onPlayer: (() -> Any?) -> Any? = { it() }
    /** Pause after this many seconds, or never. */
    @Volatile var onSleep: (Int) -> Unit = {}

    private val pack = JSONObject(File(folder, "library.json").readText())
    private val albums = pack.getJSONArray("albums").objects()
    private val tracks = pack.getJSONArray("tracks").objects()
    private val byId = tracks.associateBy { it.getInt("id") }
    private val answers = pack.getJSONObject("answers")
    private val prefs = pack.getJSONObject("prefs")

    // Kept between runs.
    private val stateFile = File(folder, "state.json")
    private val state = runCatching { JSONObject(stateFile.readText()) }.getOrDefault(JSONObject())
    private val favourites = state.section("favourites")
    private val places = state.section("places")
    private val recent = state.section("recent")

    private val run = UUID.randomUUID().toString().take(8)
    private var edits = 0
    private var source = ""
    private var key = ""
    private var keepQueue = false
    private var stopped = true
    private var stamp = 0.0
    private var sleepAt = 0L
    private val changed = Object()
    private var changes = 0

    init {
        if (pack.optInt("format") != FORMAT) throw IOException("This demo needs a newer version of the app")
    }

    fun changed() = synchronized(changed) { changes++; changed.notifyAll() }

    fun file(track: Int) = File(folder, File(byId.getValue(track).getString("file")).name)
    fun cover(track: Int) = File(folder, File(byId.getValue(track).getString("cover")).name)
    fun track(id: Int): JSONObject = byId.getValue(id)
    fun isBook(track: Int) = byId[track]?.isBook() == true

    // ------------------------------------------------------------ requests

    fun answer(method: String, target: String, body: String): Reply = try {
        val path = target.substringBefore('?')
        val parts = path.trim('/').split('/')
        when {
            path == "/jsonrpc.js" -> rpc(JSONObject(body))
            path.startsWith("/music/") -> image(parts[1].toIntOrNull())
            path == "/api/people" -> json(people())
            path == "/api/me/prefs" -> {
                if (method == "PUT") JSONObject(body).let { change -> change.keys().forEach { prefs.getJSONObject("prefs").put(it, change.get(it)) } }
                json(if (method == "PUT") JSONObject(prefs.toString()).put("ok", true) else prefs)
            }
            path == "/api/plugins/navigation" -> json(JSONObject().put("plugins", JSONArray()))
            path == "/api/tours" -> json(JSONObject().put("enabled", false).put("tours", JSONArray()))
            path == "/api/subsonic/playing" -> Reply(200, JSON, "[]".toByteArray())
            path.startsWith("/api/players/") && path.endsWith("/prefs") && method == "PUT" -> {
                val change = JSONObject(body)
                if (!change.has("keep_queue")) throw Refused(NEEDS_SERVER)
                keepQueue = change.getBoolean("keep_queue")
                changed()
                json(JSONObject().put("ok", true))
            }
            path.startsWith("/api/mobile/v1/download/") -> json(manifest(parts[4], parts[5].toInt()))
            path.startsWith("/api/mobile/v1/media/") -> {
                val id = parts[4].toInt()
                Reply(200, "audio/ogg", ByteArray(0), file(id), revision(id))
            }
            path.startsWith("/api/mobile/v1/books/") -> {
                val at = JSONObject(body)
                save(parts[4].toInt(), at.getInt("track_id"), at.getLong("offset_ms"))
                json(places.getJSONObject(parts[4]))
            }
            else -> Reply(403, JSON, error(NEEDS_SERVER))
        }
    } catch (e: Refused) {
        Reply(403, JSON, error(e.message.orEmpty()))
    } catch (_: JSONException) {
        Reply(400, JSON, error("Bad request"))
    } catch (_: NoSuchElementException) {
        Reply(404, JSON, error("That isn’t in the demo"))
    }

    private fun json(value: JSONObject) = Reply(200, JSON, value.toString().toByteArray())
    private fun error(message: String) = JSONObject().put("error", message).toString().toByteArray()

    private fun image(track: Int?): Reply {
        val file = track?.takeIf(byId::containsKey)?.let(::cover) ?: throw NoSuchElementException()
        return Reply(200, "image/jpeg", ByteArray(0), file)
    }

    private fun people() = JSONObject().put("agent", false).put("me", 1).put("admin", false).put("player_settings", false)
        .put("server_name", "Trill demo").put("people", JSONArray().put(
            JSONObject().put("id", 1).put("name", "Demo").put("role", "adult").put("has_pin", false).put("players", JSONArray())))

    private fun revision(id: Int) = "\"demo-$id-${file(id).length()}\""

    private fun manifest(kind: String, id: Int): JSONObject {
        val list = when (kind) {
            "track" -> listOf(byId.getValue(id))
            "album" -> albumTracks(id)
            else -> places.keys().asSequence().maxByOrNull { places.getJSONObject(it).getLong("updated") }
                ?.let { albumTracks(it.toInt()) } ?: return JSONObject().put("download", JSONObject.NULL)
        }
        val first = list.firstOrNull() ?: throw NoSuchElementException()
        val album = first.getInt("album_id")
        val place = places.optJSONObject("$album")
        return JSONObject().put("download", JSONObject()
            .put("id", if (kind == "track") "track:$id" else "album:$album")
            .put("title", first.getString(if (kind == "track") "title" else "album")).put("artist", first.getString("artist"))
            .put("artwork_track_id", first.getInt("id")).put("book_id", if (first.isBook()) album else JSONObject.NULL)
            .put("position_ms", place?.getLong("position_ms") ?: 0).put("updated", place?.get("updated") ?: JSONObject.NULL)
            .put("tracks", JSONArray(list.map {
                JSONObject().put("id", it.getInt("id")).put("title", it.getString("title")).put("artist", it.getString("artist"))
                    .put("duration_ms", it.millis()).put("bytes", file(it.getInt("id")).length()).put("mime", "audio/ogg")
                    .put("revision", revision(it.getInt("id")))
            })))
    }

    // ------------------------------------------------------------ commands

    private class Command(words: List<String>) {
        val tags = words.drop(1).filter { TAG.matches(it) }.associate { it.substringBefore(':') to it.substringAfter(':') }
        val words = words.filterIndexed { i, word -> i == 0 || !TAG.matches(word) }
        operator fun get(i: Int) = words.getOrElse(i) { "" }
        fun number(i: Int, default: Int) = get(i).toIntOrNull() ?: default
        fun id(tag: String) = tags[tag]?.toIntOrNull()
        val library get() = if (tags["library_id"] == "audiobooks") "audiobooks" else "music"
    }

    private fun rpc(request: JSONObject): Reply {
        val params = request.getJSONArray("params")
        val words = params.getJSONArray(1).let { list -> (0 until list.length()).map { list.get(it).toString() } }
        val reply = JSONObject().put("id", request.opt("id"))
        try {
            reply.put("result", run(words))
        } catch (e: Refused) {
            reply.put("error", e.message)
        } catch (_: NoSuchElementException) {
            reply.put("error", "That isn’t in the demo")
        }
        return json(reply)
    }

    private fun run(words: List<String>): JSONObject {
        val c = Command(words)
        val recorded = (listOf(c[0]) + words.drop(1).filter { it.toIntOrNull() == null && !it.startsWith("shuffle_seed:") }).joinToString(" ")
        return when (c[0]) {
            "bookinfo" -> bookInfo(c.id("album_id"), answers.getJSONObject(recorded))
            in PLAYER_COMMANDS -> onPlayer { control(c) } as JSONObject
            "serverstatus" -> onPlayer { serverStatus() } as JSONObject
            "albums" -> albums(c)
            "titles" -> page(c, "titles_loop", titles(c))
            "artists" -> page(c, "artists_loop", artists(c))
            "listening" -> page(c, "items", listening(c.library))
            "mixes" -> mixes(c)
            "favorites" -> favourites(c)
            "books" -> when (c[1]) {
                "forget" -> { places.remove("${c.id("album_id")}"); persist(); JSONObject() }
                "series" -> page(c, "series_loop", emptyList())
                else -> throw Refused(NEEDS_SERVER)
            }
            "bedtime" -> if (c[1] == "prompt") JSONObject().put("show", false) else throw Refused(NEEDS_SERVER)
            "classical" -> if (c[1] == "count") JSONObject().put("albums", 0).put("artists", JSONObject()) else throw Refused(NEEDS_SERVER)
            "christmas" -> if (c[1] != "play") JSONObject().put("count", 0) else throw Refused(NEEDS_SERVER)
            "savedplaylists" -> if (c[1] == "list") JSONObject().put("playlists", JSONArray()) else throw Refused(NEEDS_SERVER)
            "queuehistory" -> JSONObject().put("count", 0).put("queues", JSONArray())
            // About the music: nothing more is known than the pack says.
            "albumdetails", "albuminfo", "bookextra", "albumpopularity", "artistinfo", "artistalbums", "toptracks", "searchartists",
            "lyrics", "genres", "years" -> answers.optJSONObject(recorded) ?: JSONObject()
            else -> throw Refused(NEEDS_SERVER)
        }
    }

    // ------------------------------------------------------------ the library

    private fun JSONObject.isBook() = optString("library") == "audiobooks"
    private fun JSONObject.millis() = (getDouble("duration") * 1000).toLong()
    private fun albumTracks(id: Int) = tracks.filter { it.getInt("album_id") == id }
    private fun matches(text: String, search: String) = text.contains(search.trim(), ignoreCase = true)

    private fun page(c: Command, name: String, rows: List<JSONObject>): JSONObject {
        val start = c.number(1, 0)
        return JSONObject().put("count", rows.size).put(name, JSONArray(rows.drop(start).take(c.number(2, 100))))
    }

    private fun titles(c: Command): List<JSONObject> {
        c.tags["track_id"]?.let { ids -> return ids.split(',').mapNotNull { byId[it.trim().toIntOrNull()] } }
        val album = c.id("album_id")
        return tracks.filter { track ->
            (if (album != null) track.getInt("album_id") == album else track.optString("library") == c.library) &&
                (c.id("artist_id")?.let { it == track.getInt("artist_id") } ?: true) &&
                (c.id("genre_id")?.let { it == track.getInt("genre_id") } ?: true) &&
                (c.id("year")?.let { it == track.getInt("year") } ?: true) &&
                (c.tags["search"]?.let { matches("${track.getString("title")} ${track.getString("artist")}", it) } ?: true)
        }
    }

    private fun albums(c: Command): JSONObject {
        val chosen = c.id("album_id")
        val within = titles(c.takeIf { it.tags.keys.any(FILTERS::contains) } ?: Command(listOf("titles", "library_id:${c.library}")))
            .map { it.getInt("album_id") }.toSet()
        var rows = albums.filter {
            if (chosen != null) it.getInt("id") == chosen
            else it.getString("library") == c.library && (it.getInt("id") in within ||
                c.tags["search"]?.let { term -> matches("${it.getString("album")} ${it.getString("artist")}", term) } == true)
        }
        when (c.tags["sort"]) {
            "random" -> rows = rows.shuffled(seed(c))
            "artist" -> rows = rows.sortedBy { it.getString("artist") }
            "year", "yearalbum" -> rows = rows.sortedBy { it.getInt("year") }
            "recentlyplayed" -> rows = rows.filter { recent.has(it.get("id").toString()) }.sortedByDescending { recent.getLong(it.get("id").toString()) }
            "similar" -> rows = emptyList()
        }
        return page(c, "albums_loop", rows)
    }

    private fun seed(c: Command) = kotlin.random.Random(c.tags["shuffle_seed"]?.toLongOrNull() ?: 0)

    private fun artists(c: Command) = pack.getJSONArray("artists").objects().filter { artist ->
        c.tags["search"]?.let { matches(artist.getString("artist"), it) } ?: true
    }

    /** Music played lately, or books with a place kept. */
    private fun listening(library: String): List<JSONObject> = albums.filter { it.getString("library") == library }.mapNotNull { album ->
        val id = album.get("id").toString()
        val place = places.optJSONObject(id)
        val updated = (if (library == "audiobooks") place?.getLong("updated") else recent.optLong(id).takeIf { it > 0 }) ?: return@mapNotNull null
        JSONObject().put("album_id", id.toInt()).put("kind", if (library == "audiobooks") "book" else "album")
            .put("title", album.getString("album")).put("artist", album.getString("artist"))
            .put("artwork_track_id", album.getInt("artwork_track_id")).put("position_ms", place?.getLong("position_ms") ?: 0)
            .put("duration_ms", albumTracks(id.toInt()).sumOf { it.millis() }).put("updated", updated)
    }.sortedByDescending { it.getLong("updated") }

    private fun mixes(c: Command): JSONObject {
        val ids = tracks.filterNot { it.isBook() }.shuffled(seed(c)).map { it.getInt("id") }
        val covers = ids.distinctBy { byId.getValue(it).getInt("album_id") }.take(4)
        return JSONObject().put("play_for_me", JSONArray(ids)).put("mixes", JSONArray().put(JSONObject().put("title", "Library shuffle")
            .put("subtitle", covers.map { byId.getValue(it).getString("artist") }.distinct().joinToString(", "))
            .put("covers", JSONArray(covers)).put("track_ids", JSONArray(ids))))
    }

    private fun bookInfo(id: Int?, book: JSONObject): JSONObject {
        val place = places.optJSONObject("$id")
        return JSONObject(book.toString()).put("position_ms", place?.getLong("position_ms") ?: 0).put("updated", place?.get("updated") ?: JSONObject.NULL)
    }

    private fun favourites(c: Command): JSONObject = when (c[1]) {
        "song", "album" -> {
            val id = c.id("track_id") ?: c.id("album_id") ?: throw NoSuchElementException()
            val url = "trill:${if (c[1] == "song") "track" else "album"}:$id"
            when (c.tags["save"]) {
                "1" -> favourites.put(url, if (c[1] == "song") byId.getValue(id).getString("title") else albumTracks(id).first().getString("album"))
                "0" -> favourites.remove(url)
            }
            if ("save" in c.tags) persist()
            JSONObject().put("saved", favourites.has(url))
        }
        "items" -> {
            val rows = favourites.keys().asSequence().map { url ->
                JSONObject().put("id", url).put("name", favourites.getString(url)).put("url", url).put("isaudio", 1)
                    .put("type", "audio").put("player", "u:1").put("personal", true)
            }.toList()
            JSONObject().put("count", rows.size).put("loop_loop", JSONArray(rows))
        }
        "delete" -> { favourites.remove(c.tags["item_id"].orEmpty()); persist(); JSONObject() }
        "playlist" -> onPlayer {
            val (kind, id) = c.tags["item_id"].orEmpty().removePrefix("trill:").split(':')
            control(Command(listOf("playlistcontrol", "cmd:load", "${kind}_id:$id", *listOfNotNull(c.tags["queue_revision"]?.let { "queue_revision:$it" }).toTypedArray())))
        } as JSONObject
        else -> throw Refused(NEEDS_SERVER)
    }

    private fun persist() = synchronized(stateFile) {
        val fresh = File(folder, "state.json.new")
        fresh.writeText(state.toString())
        fresh.renameTo(stateFile)
    }

    // ------------------------------------------------------------ the player

    private fun revision() = "$run/$edits"
    private fun mode(p: DemoPlayer?) = when {
        p == null || p.queue.isEmpty() || p.ended -> "stop"
        p.playing -> "play"
        stopped -> "stop"
        else -> "pause"
    }

    private fun edited() {
        edits++
        stamp = System.currentTimeMillis() / 1000.0
    }

    /** Keep the place in a book, and what was played. Called as the phone plays. */
    fun remember() {
        val p = player ?: return
        val track = byId[p.queue.getOrNull(p.index)?.first] ?: return
        if (stopped && !p.playing) return
        if (track.isBook()) save(track.getInt("album_id"), track.getInt("id"), p.position)
        else if (!recent.has(track.get("album_id").toString()) || p.playing) {
            recent.put(track.get("album_id").toString(), System.currentTimeMillis() / 1000)
            persist()
        }
    }

    private fun save(book: Int, chapter: Int, offset: Long) {
        val chapters = albumTracks(book)
        val before = chapters.takeWhile { it.getInt("id") != chapter }.sumOf { it.millis() }
        places.put("$book", JSONObject().put("position_ms", before + offset).put("updated", System.currentTimeMillis() / 1000))
        persist()
    }

    private fun load(p: DemoPlayer, ids: List<Int>, index: Int, position: Long, title: String, name: String) {
        source = title
        key = name
        stopped = false
        edited()
        p.load(ids.map { it to "source" }, index, position)
        p.play()
        remember()
    }

    /** Move to a place in a book, counted from its start. */
    private fun bookAt(chapters: List<JSONObject>, position: Long): Pair<Int, Long> {
        var left = position.coerceAtLeast(0)
        for ((i, chapter) in chapters.withIndex()) {
            if (left < chapter.millis() || i == chapters.lastIndex) return i to left.coerceAtMost(chapter.millis())
            left -= chapter.millis()
        }
        return 0 to 0
    }

    private fun control(c: Command): JSONObject {
        if (c[0] == "status") return status(c)
        val p = player ?: throw Refused("This phone’s player is still starting")
        val none = JSONObject()
        c.tags["queue_revision"]?.let { if (it != revision()) throw Refused("The queue changed. Try again from the updated queue.") }
        try {
            when (c[0]) {
                "play" -> resume(p)
                "pause" -> if (c[1] == "1" || c[1].isEmpty() && p.playing) p.pause() else resume(p)
                "stop" -> stop(p)
                "power" -> if (c[1] == "0") stop(p)
                "time" -> p.seek(p.index, (moved(c[1], p.position / 1000.0) * 1000).toLong())
                "bookseek" -> {
                    val chapters = p.queue.map { byId.getValue(it.first) }
                    val now = chapters.take(p.index).sumOf { it.millis() } + p.position
                    val (index, position) = bookAt(chapters, moved(c[1], now.toDouble()).toLong())
                    p.seek(index, position)
                }
                "mixer" -> if (c[1] == "volume") p.volume = moved(c[2], p.volume.toDouble()).toInt().coerceIn(0, 100)
                "sleep" -> {
                    val seconds = c.number(1, 0)
                    sleepAt = if (seconds > 0) System.currentTimeMillis() + seconds * 1000L else 0
                    onSleep(seconds)
                }
                "battery" -> {}
                "playlistcontrol" -> return playlistControl(p, c)
                "playlist" -> return playlist(p, c)
                else -> throw Refused(NEEDS_SERVER)
            }
        } finally {
            changed()
        }
        remember()
        return none
    }

    private fun moved(value: String, from: Double): Double {
        val number = value.toDoubleOrNull() ?: throw Refused("Bad position")
        return (if (value[0] in "+-") from + number else number).coerceAtLeast(0.0)
    }

    private fun resume(p: DemoPlayer) {
        if (p.ended) p.seek(0, 0)
        stopped = false
        p.play()
    }

    private fun stop(p: DemoPlayer) {
        remember()
        p.pause()
        if (!stopped && p.queue.isNotEmpty() && !isBook(p.queue[p.index].first)) p.seek(p.index, 0)
        stopped = true
    }

    private fun playlistControl(p: DemoPlayer, c: Command): JSONObject {
        val album = c.id("album_id")
        val list = titles(c).let { if (c.tags["order"] == "shuffle") it.shuffled() else it }
        val ids = list.map { it.getInt("id") }
        if (ids.isEmpty()) throw Refused("No playable tracks")
        if ((c.tags["cmd"] ?: "load") != "load") return enqueue(p, c.tags["cmd"].orEmpty(), ids)
        if (keepQueue && p.queue.isNotEmpty()) return enqueue(p, "after", ids).put("kept", true)
        val index = c.id("play_index")
        if (album != null && list[0].isBook()) {
            val from = c.tags["from_ms"]?.toLongOrNull() ?: if (index != null) list.take(index).sumOf { it.millis() }
                else if ("restart" in c.tags) 0 else places.optJSONObject("$album")?.getLong("position_ms") ?: 0
            val (chapter, offset) = bookAt(list, from.takeIf { it < list.sumOf { t -> t.millis() } } ?: 0)
            load(p, ids, chapter, offset, list[0].getString("album"), "book:$album")
            return JSONObject().put("resumed_at", from.takeIf { it > 0 }?.let { "%d:%02d".format(it / 60_000, it / 1000 % 60) } ?: JSONObject.NULL)
        }
        if ((index ?: 0) !in ids.indices) throw Refused("This collection changed. Open it again.")
        load(p, ids, index ?: 0, 0, if (album != null) list[0].getString("album") else c.tags["source"].orEmpty(), if (album != null) "album:$album" else "")
        return JSONObject().put("count", ids.size).put("kept", false)
    }

    private fun upcoming(p: DemoPlayer) = if (p.ended) p.queue.size else (p.index + 1).coerceAtMost(p.queue.size)

    private fun enqueue(p: DemoPlayer, how: String, ids: List<Int>): JSONObject {
        val first = upcoming(p)
        val (at, role) = when {
            how == "after" || key.startsWith("book:") -> p.queue.size to "after"
            how == "insert" -> first to "manual"
            else -> (first + p.queue.drop(first).takeWhile { it.second == "manual" }.size) to "manual"
        }
        edited()
        val idle = p.queue.isEmpty()
        p.add(at, ids.map { it to role })
        if (idle) resume(p)
        return JSONObject().put("count", ids.size).put("at", at).put("queue_revision", revision())
    }

    private fun playlist(p: DemoPlayer, c: Command): JSONObject {
        fun position(i: Int) = c[i].toIntOrNull()?.takeIf { it in p.queue.indices } ?: throw Refused("That’s no longer in the queue")
        when (c[1]) {
            "index" -> {
                val to = if (c[2].startsWith("+") || c[2].startsWith("-")) p.index + c.number(2, 0) else position(2)
                if (to in p.queue.indices) p.seek(to, 0)
                else if (to < 0) p.seek(0, 0)
                else if (p.repeat == 2) p.seek(0, 0)
                else throw Refused("That’s the end of the queue")
                resume(p)
                remember()
            }
            "repeat" -> p.repeat = c.number(2, 0)
            "clear" -> { stop(p); edited(); source = ""; key = ""; p.load(emptyList(), 0, 0) }
            "clearmanual" -> return dropped(p) { i, item -> i >= upcoming(p) && item.second in listOf("manual", "after") }
            "undoadd" -> {
                val range = c.number(2, 0) until c.number(2, 0) + c.number(3, 0)
                return dropped(p) { i, _ -> i in range }
            }
            "delete" -> { val at = position(2); return dropped(p) { i, _ -> i == at } }
            "deletegroup" -> return dropped(p) { _, item ->
                val track = byId.getValue(item.first)
                c.id("artist_id") == track.getInt("artist_id") || c.id("album_id") == track.getInt("album_id")
            }
            "move" -> { val from = position(2); val to = position(3); edited(); p.move(from, to) }
            else -> throw Refused(NEEDS_SERVER)
        }
        return JSONObject()
    }

    private fun dropped(p: DemoPlayer, which: (Int, Pair<Int, String>) -> Boolean): JSONObject {
        val chosen = p.queue.withIndex().filter { (i, item) -> which(i, item) }.map { it.index }
        edited()
        chosen.asReversed().forEach(p::remove)
        return JSONObject().put("removed", chosen.size)
    }

    private fun status(c: Command): JSONObject {
        val p = player
        val queue = p?.queue.orEmpty()
        val mode = mode(p)
        val left = (sleepAt - System.currentTimeMillis()) / 1000
        val result = JSONObject().put("player_name", playerName).put("player_connected", if (p == null) 0 else 1).put("power", 1)
            .put("mode", mode).put("mixer volume", p?.volume ?: 0).put("playlist repeat", p?.repeat ?: 0).put("playlist shuffle", 0)
            .put("playlist mode", "off").put("keep_queue", if (keepQueue) 1 else 0).put("digital_volume_control", 0).put("local_volume", true)
            .put("playlist_timestamp", stamp).put("playlist_tracks", queue.size).put("queue_revision", revision()).put("queue_source", source)
            .put("queue_key", key).put("queue_pending", false).put("queue_finished", p?.ended == true)
            .put("queue_manual", 0).put("queue_can_after", false).put("queue_sections", JSONArray())
        if (left > 0) result.put("will_sleep_in", left).put("sleep", left)
        if (p == null || queue.isEmpty()) return result
        val index = p.index.coerceIn(queue.indices)
        val track = byId.getValue(queue[index].first)
        val rest = queue.withIndex().drop(upcoming(p))
        val sections = JSONArray()
        if (!p.ended) sections.put(JSONObject().put("start", index).put("kind", "current"))
        rest.forEachIndexed { i, (at, item) ->
            if (i == 0 || rest[i - 1].value.second != item.second) sections.put(JSONObject().put("start", at).put("kind", item.second))
        }
        result.put("queue_sections", sections).put("queue_manual", rest.count { it.value.second != "source" })
            .put("queue_can_after", !track.isBook() && rest.any { it.value.second == "source" })
            .put("playlist_cur_index", "$index").put("time", p.position / 1000.0).put("rate", if (mode == "play") 1 else 0)
            .put("duration", track.getDouble("duration")).put("can_seek", 1).put("remote", 0)
        if (track.isBook()) {
            val chapters = albumTracks(track.getInt("album_id"))
            val chapter = chapters.indexOf(track)
            result.put("audiobook", JSONObject().put("album_id", track.getInt("album_id")).put("title", track.getString("album"))
                .put("author", track.getString("artist")).put("duration_ms", chapters.sumOf { it.millis() })
                .put("position_ms", chapters.take(chapter).sumOf { it.millis() } + p.position)
                .put("chapter", chapter + 1).put("chapters", chapters.size))
        }
        val (start, count) = if (c[1] == "-") index to minOf(c.number(2, 0), 1) else c.number(1, index) to c.number(2, 0)
        if (count > 0) result.put("playlist_loop", JSONArray(queue.withIndex().drop(start).take(count).map { (i, item) ->
            JSONObject(byId.getValue(item.first).toString()).put("playlist index", i).put("queue_role", item.second)
        }))
        return result
    }

    private fun serverStatus(): JSONObject {
        val p = player
        val mode = mode(p)
        val row = JSONObject().put("playerindex", "0").put("playerid", playerId).put("name", playerName).put("model", "squeezelite")
            .put("modelname", "Android").put("power", 1).put("isplaying", if (mode == "play") 1 else 0).put("isplayer", 1)
            .put("canpoweroff", 0).put("connected", if (p == null) 0 else 1).put("local_volume", true)
            .put("playback_state", if (mode == "play") "Playing" else "Idle")
        return JSONObject().put("player count", 1).put("players_loop", JSONArray().put(row)).put("local_player", true)
            .put("picker_states", JSONObject().put(playerId, JSONObject().put("mode", mode)))
    }

    // ------------------------------------------------------------ live updates

    /** The live connection: waits for a change, then tells the page. Never null: a quiet spell is a comment. */
    inner class Events(private val tags: String) {
        private var seen = -1

        fun next(): ByteArray {
            val first = seen < 0
            synchronized(changed) {
                if (changes == seen) changed.wait(15_000)
                if (changes == seen) return ":\n\n".toByteArray()
                seen = changes
            }
            val server = onPlayer { serverStatus() } as JSONObject
            val status = onPlayer { status(Command(listOf("status", "-", "1", tags))) } as JSONObject
            val players = JSONObject().put("players", server.get("players_loop")).put("states", server.get("picker_states")).put("local_player", true)
            return ((if (first) "event: hello\ndata: {\"build\":\"demo\"}\n\n" else "") +
                "event: players\ndata: $players\n\nevent: status\ndata: $status\n\n").toByteArray()
        }
    }

    private class Refused(message: String) : Exception(message)

    companion object {
        const val FORMAT = 1
        private const val JSON = "application/json"
        private const val NEEDS_SERVER = "The demo doesn’t include this. It needs a Trill server."
        private val TAG = Regex("[a-z_]+:.*", RegexOption.DOT_MATCHES_ALL)
        private val FILTERS = setOf("artist_id", "genre_id", "year", "search")
        private val PLAYER_COMMANDS = setOf("status", "play", "pause", "stop", "power", "time", "bookseek", "mixer", "sleep", "battery",
            "playlistcontrol", "playlist")

        private fun JSONObject.section(name: String) = optJSONObject(name) ?: JSONObject().also { put(name, it) }
    }
}
