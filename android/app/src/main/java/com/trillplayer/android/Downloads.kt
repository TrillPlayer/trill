package com.trillplayer.android

import android.content.Context
import androidx.room.Dao
import androidx.room.Database
import androidx.room.Entity
import androidx.room.Query
import androidx.room.Room
import androidx.room.RoomDatabase
import androidx.room.Upsert
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit

@Entity(primaryKeys = ["owner", "id"])
internal data class Download(
    val owner: String,
    val id: String,
    val title: String,
    val artist: String,
    val manifest: String,
    val ready: Boolean,
    val pinned: Boolean,
    val error: String? = null,
) {
    fun details() = JSONObject(manifest)
    fun tracks() = details().optJSONArray("tracks").objects()
    fun artwork(context: Context) = File(folder(context), "cover.jpg")
    fun bytes() = tracks().sumOf { it.optLong("bytes") }
    fun folder(context: Context) = File(context.filesDir, "downloads/$owner/${digest(id)}")
    fun file(context: Context, track: JSONObject) =
        File(folder(context), "${track.getLong("id")}-${digest(track.getString("revision"))}")
}

@Entity(primaryKeys = ["owner", "book"])
internal data class ListeningPosition(
    val owner: String,
    val book: Long,
    val chapter: Long,
    val chapterOffset: Long,
    val position: Long,
    val basePosition: Long,
    val baseUpdated: Long?,
    val pending: Boolean,
    val conflict: Boolean = false,
)

@Dao
internal interface DownloadsDao {
    @Query("SELECT * FROM Download WHERE owner = :owner ORDER BY title")
    fun observe(owner: String): Flow<List<Download>>

    @Query("SELECT * FROM Download WHERE owner = :owner AND id = :id")
    suspend fun get(owner: String, id: String): Download?

    @Query("SELECT * FROM Download WHERE owner = :owner AND pinned = 0")
    suspend fun automatic(owner: String): List<Download>

    @Upsert
    suspend fun save(download: Download)

    @Query("UPDATE Download SET ready = :ready, error = :error WHERE owner = :owner AND id = :id")
    suspend fun mark(owner: String, id: String, ready: Boolean, error: String?)

    @Query("DELETE FROM Download WHERE owner = :owner AND id = :id")
    suspend fun delete(owner: String, id: String)

    @Query("DELETE FROM ListeningPosition WHERE owner = :owner")
    suspend fun forgetPositions(owner: String)

    @Query("SELECT * FROM ListeningPosition WHERE owner = :owner AND book = :book")
    suspend fun position(owner: String, book: Long): ListeningPosition?

    @Query("SELECT * FROM ListeningPosition WHERE owner = :owner AND pending AND NOT conflict")
    suspend fun pending(owner: String): List<ListeningPosition>

    @Upsert
    suspend fun save(position: ListeningPosition)

    @Query("""UPDATE ListeningPosition SET basePosition = :serverPosition, baseUpdated = :updated,
        pending = CASE WHEN :accepted AND chapter = :chapter AND chapterOffset = :chapterOffset THEN 0 ELSE pending END,
        conflict = NOT :accepted
        WHERE owner = :owner AND book = :book""")
    suspend fun acknowledge(owner: String, book: Long, chapter: Long, chapterOffset: Long,
                            serverPosition: Long, updated: Long?, accepted: Boolean)

    @Query("SELECT * FROM ListeningPosition WHERE owner = :owner AND conflict")
    fun conflicts(owner: String): Flow<List<ListeningPosition>>

    @Query("""UPDATE ListeningPosition SET conflict = 0, pending = :keepPhone,
        position = CASE WHEN :keepPhone THEN position ELSE basePosition END
        WHERE owner = :owner AND book = :book""")
    suspend fun resolve(owner: String, book: Long, keepPhone: Boolean)
}

@Database(entities = [Download::class, ListeningPosition::class], version = 1, exportSchema = false)
internal abstract class DownloadsDb : RoomDatabase() {
    abstract fun downloads(): DownloadsDao

    companion object {
        @Volatile private var instance: DownloadsDb? = null
        fun get(context: Context): DownloadsDb = instance ?: synchronized(this) {
            instance ?: Room.databaseBuilder(context.applicationContext, DownloadsDb::class.java, "offline.db")
                .build().also { instance = it }
        }
    }
}

internal class Downloads(private val context: Context) {
    private val work = WorkManager.getInstance(context)
    private val preferences = context.getSharedPreferences("downloads", Context.MODE_PRIVATE)
    val dao = DownloadsDb.get(context).downloads()
    private val constraint = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()
    fun autoEnabled(owner: String) = preferences.getBoolean(owner, false)

    suspend fun queue(owner: String, manifest: JSONObject, pinned: Boolean) {
        val id = manifest.getString("id")
        val previous = dao.get(owner, id)
        val updated = Download(owner, id, manifest.getString("title"), manifest.optString("artist"),
            manifest.toString(), ready = false, pinned = pinned || previous?.pinned == true)
        // A progress-only manifest change leaves completed audio available.
        val ready = updated.tracks().all { track -> updated.file(context, track).length() == track.getLong("bytes") }
        dao.save(updated.copy(ready = ready))
        if (!ready) {
            val request = OneTimeWorkRequestBuilder<MediaDownloadWorker>().setConstraints(constraint)
                .setInputData(workDataOf("owner" to owner, "id" to id)).build()
            work.enqueueUniqueWork("download:$owner:$id", ExistingWorkPolicy.KEEP, request)
        }
    }

    suspend fun remove(item: Download) {
        dao.delete(item.owner, item.id)
        work.cancelUniqueWork("download:${item.owner}:${item.id}")
        item.folder(context).deleteRecursively()
    }

    /** Remove everything kept for a listener who won't be back. */
    suspend fun forget(owner: String) {
        work.cancelUniqueWork("sync:$owner")
        work.cancelUniqueWork("periodic:$owner")
        dao.observe(owner).first().forEach { remove(it) }
        dao.forgetPositions(owner)
        preferences.edit().remove(owner).apply()
    }

    fun refresh(account: Account) {
        val input = workDataOf("owner" to account.key)
        val request = OneTimeWorkRequestBuilder<HomeSyncWorker>().setConstraints(constraint).setInputData(input).build()
        work.enqueueUniqueWork("sync:${account.key}", ExistingWorkPolicy.KEEP, request)
        val periodic = PeriodicWorkRequestBuilder<HomeSyncWorker>(15, TimeUnit.MINUTES)
            .setConstraints(constraint).setInputData(input).build()
        work.enqueueUniquePeriodicWork("periodic:${account.key}", ExistingPeriodicWorkPolicy.KEEP, periodic)
    }

    fun setAuto(account: Account, enabled: Boolean) {
        preferences.edit().putBoolean(account.key, enabled).apply()
        refresh(account)
    }
}

class MediaDownloadWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val owner = inputData.getString("owner") ?: return@withContext Result.failure()
        val id = inputData.getString("id") ?: return@withContext Result.failure()
        val api = TrillConnection(applicationContext)
        val downloads = Downloads(applicationContext)
        val account = api.account?.takeIf { it.key == owner } ?: return@withContext Result.failure()
        val item = downloads.dao.get(owner, id) ?: return@withContext Result.success()
        try {
            val folder = item.folder(applicationContext)
            if (!folder.isDirectory && !folder.mkdirs()) throw IOException("Cannot create download folder")
            val cover = item.artwork(applicationContext)
            if (!cover.isFile) {
                try {
                    api.thumbnail(account, item.details().optLong("artwork_track_id"))?.let(cover::writeBytes)
                } catch (_: IOException) {
                    // Artwork is optional. Media files can still be played offline.
                }
            }
            val tracks = item.tracks()
            val position = item.details().optLong("position_ms")
            val chapter = tracks.runningFold(0L) { offset, track -> offset + track.optLong("duration_ms") }
                .drop(1).indexOfFirst { it > position }
            val order = if (chapter > 0) listOf(tracks[chapter]) + tracks.filterIndexed { i, _ -> i != chapter } else tracks
            for (track in order) {
                currentCoroutineContext().ensureActive()
                if (downloads.dao.get(owner, id) == null || api.account != account) return@withContext Result.success()
                downloadTrack(api, account, item.file(applicationContext, track), track)
            }
            downloads.dao.mark(owner, id, true, null)
            Result.success()
        } catch (e: IOException) {
            downloads.dao.mark(owner, id, false, e.message)
            Result.retry()
        }
    }

    private suspend fun downloadTrack(api: TrillConnection, account: Account, file: File, track: JSONObject) {
        val expected = track.getLong("bytes")
        if (file.isFile && file.length() == expected) return
        val partial = File(file.path + ".part")
        val revision = track.getString("revision")
        val offset = partial.length().takeIf { it in 1 until expected } ?: 0L
        api.media(account, track.getLong("id"), revision, offset).use { response ->
            if (!response.isSuccessful || response.header("ETag") != revision) {
                throw IOException("The file changed or is unavailable. Refresh this download at home.")
            }
            val append = response.code == 206
            if (append && response.header("Content-Range") != "bytes $offset-${expected - 1}/$expected") {
                throw IOException("Unexpected download range")
            }
            val body = response.body ?: throw IOException("Empty download")
            body.byteStream().use { input ->
                java.io.FileOutputStream(partial, append).use { output ->
                    val buffer = ByteArray(64 * 1024)
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        val count = input.read(buffer)
                        if (count < 0) break
                        output.write(buffer, 0, count)
                    }
                }
            }
        }
        if (partial.length() != expected || !partial.renameTo(file)) throw IOException("Download incomplete")
    }
}

class HomeSyncWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val api = TrillConnection(applicationContext)
        val account = api.account?.takeIf { it.key == inputData.getString("owner") } ?: return@withContext Result.success()
        val downloads = Downloads(applicationContext)
        try {
            for (position in downloads.dao.pending(account.key)) {
                val body = JSONObject().put("track_id", position.chapter).put("offset_ms", position.chapterOffset)
                    .put("previous_position_ms", position.basePosition).put("previous_updated", position.baseUpdated ?: JSONObject.NULL)
                val (accepted, server) = api.savePosition(account, position.book, body)
                val updated = if (server.isNull("updated")) null else server.getLong("updated")
                downloads.dao.acknowledge(account.key, position.book, position.chapter, position.chapterOffset,
                    server.optLong("position_ms"), updated, accepted)
            }
            if (downloads.autoEnabled(account.key)) {
                val current = api.manifest(account, "current-book", 0)
                if (current != null) {
                    downloads.queue(account.key, current, pinned = false)
                    if (downloads.dao.get(account.key, current.getString("id"))?.ready == true) {
                        downloads.dao.automatic(account.key)
                            .filter { it.id != current.getString("id") && it.id != PlaybackService.offlineDownloadId }
                            .forEach { downloads.remove(it) }
                    }
                }
            }
            Result.success()
        } catch (_: IOException) {
            Result.retry()
        }
    }
}
