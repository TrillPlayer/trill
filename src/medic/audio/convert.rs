//! Stage and verify the entire release before touching any source files.
use super::{Choice, JOB, Song};
use crate::library::{
    Format, Kind, removal,
    scan::{self, RawTrack},
};
use crate::audio::chapters::{self, Chapter};
use crate::audio::job::{self, Input, Job, Output};
use crate::server::Server;
use crate::state::SavedItem;
use lofty::{config::WriteOptions, file::TaggedFileExt, tag::TagExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Error, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Check {
    file: String,
    original_bytes: u64,
    encoded_bytes: u64,
    frames: u64,
    sample_rate: u32,
    channels: u8,
    encoded_kbps: u16,
    // A single digest is shown only after both complete decodes match.
    pcm_sha256: Option<String>,
}

fn encode(song: &Song, output: &Path, choice: Choice) -> io::Result<()> {
    if choice == Choice::Flac {
        let ext = song.path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
        let bits = if song.bits == 0 { 16 } else { song.bits.min(24) };
        let job = Job { input: Input::File { ext }, output: Output::Flac { bits }, seek_ms: 0, sound: None, strict: true };
        return job::run_into(&job, &song.path, output).map_err(|_| Error::other("Couldn't encode this file as FLAC. Check the source and free space."));
    }
    let (kbps, rate, channels) = match choice {
        Choice::Mp3 => (
            320,
            match song.rate {
                32000 | 44100 | 48000 => song.rate,
                _ => 48000,
            },
            song.channels.clamp(1, 2),
        ),
        Choice::Speech => (64, 24000, 1),
        Choice::Drama => (96, 32000, song.channels.clamp(1, 2)),
        _ => return Err(Error::other("Invalid audio profile")),
    };
    job::mp3_into(&song.path, output, rate, channels, kbps)
}

// Hash unscaled 64-bit floating-point PCM so low bits of 24/32-bit sources
// (and fractional values in float WAVs) cannot disappear in the comparison.
// Count frames from the same pipe, with bounded memory even for long books.
// Any damaged packet fails the check.
pub(crate) fn decode(path: &Path, channels: u8, hash: bool) -> io::Result<(u64, Option<String>)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let spec = serde_json::to_string(&Job { input: Input::File { ext }, output: Output::F64, seek_ms: 0, sound: None, strict: true }).map_err(Error::other)?;
    let (mut cmd, input) = crate::media_worker::decoder(&crate::media_worker::exe()?, path)?;
    let mut child = cmd.arg("--audio-job").arg(spec).arg(input).stdout(std::process::Stdio::piped()).spawn()?;
    let mut digest = Sha256::new();
    let mut pipe = child.stdout.take().unwrap();
    let bytes = (|| -> io::Result<u64> {
        let mut bytes = 0;
        let mut buf = [0; 65536];
        loop {
            let n = pipe.read(&mut buf)?;
            if n == 0 {
                return Ok(bytes);
            }
            if hash {
                digest.update(&buf[..n]);
            }
            bytes += n as u64;
        }
    })();
    drop(pipe);
    let status = child.wait()?;
    let bytes = bytes?;
    let stride = 8 * channels as u64;
    if !status.success() || bytes == 0 || stride == 0 || bytes % stride != 0 {
        return Err(Error::other("Audio did not decode cleanly to the end"));
    }
    Ok((bytes / stride, hash.then(|| super::hex(digest))))
}

// Chapter marks can shift by the MP3 encoder delay. Keep names and order
// and allow at most the same 100 ms tolerance as the decoded length.
fn chapters_match(a: &[Chapter], b: &[Chapter]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.title == y.title && x.start.abs_diff(y.start) <= 100 && x.end.abs_diff(y.end) <= 100)
}

fn tags_match(a: &RawTrack, b: &RawTrack) -> bool {
    a.album == b.album
        && a.album_artists == b.album_artists
        && a.artists == b.artists
        && a.title == b.title
        && a.track_no == b.track_no
        && a.disc == b.disc
        && a.year == b.year
        && a.genres == b.genres
        && a.composers == b.composers
        && a.compilation == b.compilation
        && a.explicit == b.explicit
        && a.series == b.series
        && a.series_part == b.series_part
}

// FFmpeg can join multiple artist fields or miss format-specific tags.
// Re-map from the original with the same tag library Trill uses to scan.
fn metadata(song: &Song, temp: &Path) -> io::Result<RawTrack> {
    let original = scan::read_file(&song.path, song.size as u64, song.mtime);
    let read = || -> io::Result<RawTrack> {
        let md = temp.symlink_metadata()?;
        Ok(scan::read_file(temp, md.len(), md.mtime()))
    };
    let mut encoded = read()?;
    let source = lofty::read_from_path(&song.path).map_err(Error::other)?;
    let dest = lofty::read_from_path(temp).map_err(Error::other)?;
    let artwork_kept = |dest: &lofty::file::TaggedFile| {
        source.tags().iter().flat_map(|t| t.pictures()).all(|p| dest.tags().iter().flat_map(|t| t.pictures()).any(|q| p.data() == q.data()))
    };
    if !tags_match(&original, &encoded) || !artwork_kept(&dest) {
        if let Some(mut tag) = source.primary_tag().or_else(|| source.first_tag()).cloned() {
            if tag.tag_type() != dest.primary_tag_type() {
                tag.re_map(dest.primary_tag_type());
            }
            tag.save_to_path(temp, WriteOptions::default()).map_err(Error::other)?;
            encoded = read()?;
        }
        if !tags_match(&original, &encoded) || !artwork_kept(&lofty::read_from_path(temp).map_err(Error::other)?) {
            return Err(Error::other("The new file would change library tags or lose artwork"));
        }
    }
    Ok(encoded)
}

fn verify(song: &Song, temp: &Path, encoded: &RawTrack, lossless: bool) -> io::Result<Check> {
    if encoded.format != Some(if lossless { Format::Flac } else { Format::Mp3 })
        || song.rate == 0
        || encoded.sample_rate == 0
        || encoded.duration_ms == 0
    {
        return Err(Error::other("Could not verify the encoded format"));
    }
    if lossless && (song.rate != encoded.sample_rate || song.channels != encoded.channels || encoded.bits < song.bits) {
        return Err(Error::other("FLAC would change the resolution or channels"));
    }
    let (frames, source) = decode(&song.path, song.channels, lossless)?;
    let (output_frames, output) = decode(temp, encoded.channels, lossless)?;
    let duration = frames * 1000 / song.rate as u64;
    if lossless {
        if source != output || frames != output_frames || duration.abs_diff(song.duration_ms as u64) > 2 {
            return Err(Error::other("Lossless verification failed. Sample counts, length or SHA-256 did not match."));
        }
    } else if duration.abs_diff(output_frames * 1000 / encoded.sample_rate as u64) > 100 {
        return Err(Error::other("The decoded MP3 length changed"));
    }
    let list = chapters::read(&song.path)?;
    if !list.is_empty() && !chapters_match(&list, &chapters::read(temp)?) {
        return Err(Error::other("This conversion would lose chapter information"));
    }
    Ok(Check {
        file: song.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        original_bytes: song.size as u64,
        encoded_bytes: encoded.size,
        frames,
        sample_rate: song.rate,
        channels: song.channels,
        encoded_kbps: encoded.bitrate_kbps,
        pcm_sha256: source,
    })
}

// The index has second-resolution mtimes. Also check inode and nanosecond
// timestamps while a potentially long conversion is in flight.
#[derive(PartialEq)]
struct Stamp(u64, u64, u64, i64, i64);

fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = path.symlink_metadata()?;
    if !m.is_file() {
        return Err(Error::other("Expected a regular file"));
    }
    Ok(Stamp(m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Change<'a> {
    song: &'a Song,
    check: Check,
    original: Stamp,
    verified: Stamp,
    staged: Temp,
    dest: PathBuf,
    backup: PathBuf,
    encoded: RawTrack,
}

fn source(song: &Song, roots: &[(PathBuf, Kind)]) -> io::Result<PathBuf> {
    let path = &song.path;
    let (index, (root, _)) = roots
        .iter()
        .enumerate()
        .find(|(_, (root, kind))| (*kind == Kind::Audiobook) == song.book && removal::plain_descendant(root, path))
        .ok_or_else(|| Error::other("This path is outside the library or contains a link"))?;
    let md = path.symlink_metadata()?;
    if !md.is_file() || md.len() != song.size as u64 || md.mtime() != song.mtime || path.canonicalize()? != *path {
        return Err(Error::other("Source changed. Rescan the library and review it again."));
    }
    Ok(PathBuf::from(format!("library-{}", index + 1)).join(path.strip_prefix(root).unwrap()))
}

fn stage<'a>(
    roots: &[(PathBuf, Kind)],
    songs: &'a [Song],
    choice: Choice,
    mut progress: impl FnMut(&Song, Option<Check>),
) -> io::Result<Vec<Change<'a>>> {
    let mut changes = Vec::new();
    let mut destinations = HashSet::new();
    let lossless = choice == Choice::Flac;
    let ext = if lossless { "flac" } else { "mp3" };
    for song in songs {
        progress(song, None);
        let backup = source(song, roots)?;
        let original = stamp(&song.path)?;
        let dest = if song.path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) { song.path.clone() } else { song.path.with_extension(ext) };
        if !destinations.insert(dest.clone()) || (dest != song.path && dest.symlink_metadata().is_ok()) {
            return Err(Error::other("A file already has the destination name"));
        }
        if let Some((_, free, _)) = super::super::statvfs(song.path.parent().unwrap())
            && free < song.size as u64 + (64 << 20)
        {
            return Err(Error::other("Not enough free space to safely stage this file"));
        }
        let path = song.path.with_file_name(format!(".trill-audio-{}.{}", crate::security::random_hex(12), ext));
        let file = File::create_new(&path)?;
        let staged = Temp(path);
        encode(song, &staged.0, choice)?;
        let mut encoded = metadata(song, &staged.0)?;
        // Chapters go in last: rewriting the tags above would drop them.
        let list = chapters::read(&song.path)?;
        if !list.is_empty() {
            chapters::write(&staged.0, &list)?;
            let md = staged.0.symlink_metadata()?;
            encoded = scan::read_file(&staged.0, md.len(), md.mtime());
        }
        let verified = stamp(&staged.0)?;
        let check = verify(song, &staged.0, &encoded, lossless)?;
        progress(song, Some(check.clone()));
        if encoded.size >= song.size as u64 {
            continue;
        }
        file.set_permissions(song.path.metadata()?.permissions())?;
        file.sync_all()?;
        changes.push(Change { song, original, verified, check, staged, dest, backup, encoded });
    }
    Ok(changes)
}

// Track IDs are also queue entries and audiobook bookmarks. Keep them
// intact when the extension changes. A later scan sees the new size and
// timestamp, just as it would after a tag edit.
fn relink(items: &mut [SavedItem], changes: &[Change<'_>]) -> bool {
    let mut changed = false;
    for item in items {
        if let SavedItem::Path(path) = item
            && let Some(c) = changes.iter().find(|c| c.song.path == Path::new(path) && c.dest != c.song.path)
        {
            *path = c.dest.to_string_lossy().into_owned();
            changed = true;
        }
    }
    changed
}

fn update_library(server: &Server, album: u32, changes: &[Change<'_>]) -> io::Result<()> {
    let lib = &server.lib;
    lib.db
        .write(|db| {
            let tx = db.transaction()?;
            for c in changes {
                let s = c.song;
                let e = &c.encoded;
                let old = s.path.to_string_lossy();
                let new = c.dest.to_string_lossy();
                let rows = tx.execute(
                    "UPDATE tracks SET file=?1, size=?2, mtime=?3, bitrate=?4, sample_rate=?5,
                bits=?6, channels=?7, format=?8, duration_ms=?9 WHERE id=?10 AND album_id=?11 AND size=?12 AND mtime=?13
                AND (SELECT path FROM dirs WHERE id=tracks.dir_id) || '/' || file = ?14",
                    rusqlite::params![
                        c.dest.file_name().unwrap().to_string_lossy(),
                        e.size as i64,
                        e.mtime,
                        e.bitrate_kbps,
                        e.sample_rate,
                        e.bits,
                        e.channels,
                        e.format.unwrap() as u8,
                        e.duration_ms,
                        s.id,
                        album,
                        s.size,
                        s.mtime,
                        old
                    ],
                )?;
                if rows != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                if old != new {
                    tx.execute("UPDATE stats SET path=?2 WHERE path=?1", [&old, &new])?;
                    tx.execute("UPDATE explicit_marks SET path=?2 WHERE path=?1", [&old, &new])?;
                }
            }
            tx.execute("UPDATE albums SET duration_ms=(SELECT sum(duration_ms) FROM tracks WHERE album_id=?1) WHERE id=?1", [album])?;
            if changes.iter().any(|c| c.dest != c.song.path) {
                let mut query = tx.prepare("SELECT id, items FROM saved_playlists")?;
                let playlists = query.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                for row in playlists {
                    let (id, json) = row?;
                    if let Ok(mut items) = serde_json::from_str::<Vec<SavedItem>>(&json)
                        && relink(&mut items, changes)
                    {
                        tx.execute("UPDATE saved_playlists SET items=?2 WHERE id=?1", rusqlite::params![id, serde_json::to_string(&items).unwrap()])?;
                    }
                }
            }
            tx.commit()
        })
        .map_err(Error::other)?;
    for c in changes {
        if c.dest != c.song.path {
            crate::library::lyrics::relink(&c.song.path, &c.dest);
        }
    }
    for player in server.state.lock().players.values_mut() {
        relink(&mut player.queue, changes);
        for past in &mut player.queue_history {
            relink(&mut past.items, changes);
        }
    }
    server.mark_dirty();
    lib.bump_generation();
    server.invalidate_views();
    super::super::folders_changed();
    server.emit(None, &["rescan", "done"]);
    Ok(())
}

fn publish(server: &Server, album: u32, roots: &[(PathBuf, Kind)], changes: &[Change<'_>]) -> io::Result<PathBuf> {
    let base = server.cfg.deleted_albums_dir();
    fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    if roots.iter().any(|(r, _)| base.starts_with(r)) {
        return Err(Error::other("The removed-albums folder must be outside the library"));
    }
    // The watcher and manual scans must see either side of the change,
    // even when archiving across filesystems takes several seconds.
    let _files = server.scan.file_changes.lock();
    let folder = base.join(format!("{} medic audio {album}-{:016x}", chrono::Local::now().format("%Y-%m-%d"), fastrand::u64(..)));
    fs::create_dir(&folder)?;
    let map: Vec<_> = changes
        .iter()
        .map(|c| {
            serde_json::json!({
                "original": c.song.path, "recovered": folder.join(&c.backup), "replacement": c.dest, "verification": c.check
            })
        })
        .collect();
    let mut manifest = File::create_new(folder.join(removal::RESTORE))?;
    serde_json::to_writer_pretty(&mut manifest, &map)?;
    manifest.sync_all()?;
    let mut moved = 0;
    let mut installed = 0;
    let result = (|| {
        for c in changes {
            source(c.song, roots)?;
            if stamp(&c.song.path)? != c.original || stamp(&c.staged.0)? != c.verified {
                return Err(Error::other("A file changed during verification"));
            }
            removal::move_file(&c.song.path, &folder.join(&c.backup))?;
            moved += 1;
            crate::intake::rename_exclusive(&c.staged.0, &c.dest)?;
            installed += 1;
        }
        update_library(server, album, changes)
    })();
    if let Err(error) = result {
        let mut restored = true;
        for (i, c) in changes[..moved].iter().enumerate().rev() {
            if i < installed {
                restored &= stamp(&c.dest).is_ok_and(|s| s == c.verified) && crate::intake::rename_exclusive(&c.dest, &c.staged.0).is_ok();
            }
            restored &= removal::move_file(&folder.join(&c.backup), &c.song.path).is_ok();
        }
        if !restored {
            return Err(Error::other(format!("Could not restore every file. See {}. {error}", folder.display())));
        }
        return Err(error);
    }
    Ok(folder)
}

pub(super) fn run(server: &Server, album: u32, songs: &[Song], choice: Choice) -> Result<String, String> {
    let roots = super::super::roots(server);
    let changes = stage(&roots, songs, choice, |song, check| {
        let mut job = JOB.lock();
        let job = job.as_mut().unwrap();
        if let Some(check) = check {
            job.checks.push(check);
        } else {
            job.message = song.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        }
    })
    .map_err(|e| format!("No files changed. {} · {e}", JOB.lock().as_ref().unwrap().message))?;
    if changes.is_empty() {
        return Ok("No smaller files. Trill kept all originals in place.".into());
    }
    JOB.lock().as_mut().unwrap().message = "Saving verified files…".into();
    let folder = publish(server, album, &roots, &changes).map_err(|e| e.to_string())?;
    let saved = changes.iter().map(|c| c.song.size as u64 - c.encoded.size).sum();
    let count = if songs.len() == 1 { "1 file".into() } else { format!("{} of {} files", changes.len(), songs.len()) };
    Ok(format!("Replaced {count}. Library size reduced by {}. Originals saved in {}.", super::human(saved), folder.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_worker;
    use crate::medic::songs_for;

    #[test]
    fn check_chapter_titles_and_timestamps() {
        let input = Chapter { title: "First".into(), start: 1000, end: 2000 };
        let mut output = Chapter { title: "First".into(), start: 954, end: 1954 };
        let matches = |c: &Chapter| chapters_match(std::slice::from_ref(&input), std::slice::from_ref(c));
        assert!(matches(&output));
        output.title.clear();
        assert!(!matches(&output));
        output.title = input.title.clone();
        output.start = 0;
        assert!(!matches(&output));
    }

    /// Five seconds of a 24-bit, 96 kHz stereo tone, tagged.
    fn generate(path: &Path, tone: u32) {
        use lofty::tag::{Accessor, ItemKey, Tag, TagType};
        let (rate, frames) = (96000u32, 480000u32);
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + frames * 6).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 6).to_le_bytes());
        wav.extend(6u16.to_le_bytes());
        wav.extend(24u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((frames * 6).to_le_bytes());
        for n in 0..frames {
            let v = ((n as f64 * tone as f64 * std::f64::consts::TAU / rate as f64).sin() * 4_000_000.0) as i32;
            let b = v.to_le_bytes();
            wav.extend([b[0], b[1], b[2], b[0], b[1], b[2]]);
        }
        fs::write(path, wav).unwrap();
        let mut tag = Tag::new(TagType::RiffInfo);
        tag.set_title("Test".into());
        tag.set_artist("Trill".into());
        tag.set_album("Release".into());
        tag.insert_text(ItemKey::TrackNumber, "1".into());
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    #[test]
    #[ignore = "needs a built target/debug/trill and LAME"]
    fn round_trip_and_publish() {
        let _ = media_worker::configure_workers(false);
        let dir = std::env::temp_dir().join(format!("trill-medic-{}", crate::security::random_hex(12)));
        let music = dir.join("music");
        fs::create_dir_all(&music).unwrap();
        let path = music.join("Test 01.wav");
        let mut cfg = crate::config::Config::default();
        cfg.data_dir = dir.join("data");
        cfg.library.music_dirs = vec![music.clone()];
        let (server, _) = Server::new(cfg);
        let roots = vec![(music.clone(), Kind::Music)];
        generate(&path, 440);
        let lib = &server.lib;
        assert!(scan::refresh(lib, &roots, std::slice::from_ref(&path)));
        let id = lib.find_track_by_path(&path).unwrap();
        let album = lib.track(id).unwrap().album_id.unwrap();
        let songs = songs_for(lib, Some(album)).remove(&album).unwrap();
        let song = &songs[0];
        assert_eq!(song.bits, 24);
        let original = fs::read(&path).unwrap();
        lib.set_rating(&path, 90);
        let collision = path.with_extension("mp3");
        fs::write(&collision, "existing").unwrap();
        assert!(stage(&roots, &songs, Choice::Mp3, |_, _| {}).is_err());
        assert_eq!(fs::read(&collision).unwrap(), b"existing");
        fs::remove_file(collision).unwrap();
        for (choice, rate, channels) in [(Choice::Mp3, 48000, 2), (Choice::Speech, 24000, 1), (Choice::Drama, 32000, 2)] {
            let mp3 = stage(&roots, &songs, choice, |_, check| {
                if let Some(check) = check {
                    assert!(check.pcm_sha256.is_none());
                }
            })
            .unwrap();
            assert_eq!(mp3.len(), 1);
            assert_eq!((mp3[0].encoded.sample_rate, mp3[0].encoded.channels), (rate, channels));
        }
        let changes = stage(&roots, &songs, Choice::Flac, |_, check| {
            if let Some(check) = check {
                assert_eq!(check.pcm_sha256.unwrap().len(), 64);
                assert_eq!(check.frames, 480000);
            }
        })
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].encoded.bits, 24);
        let other = dir.join("different.wav");
        generate(&other, 441);
        assert!(verify(song, &other, &changes[0].encoded, true).unwrap_err().to_string().contains("SHA-256"));
        let dest = path.with_extension("flac");
        // A race with another writer during staging must roll back the move.
        fs::write(&dest, "existing").unwrap();
        assert!(publish(&server, album, &roots, &changes).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
        fs::remove_file(&dest).unwrap();
        let folder = publish(&server, album, &roots, &changes).unwrap();
        assert_eq!(fs::read(folder.join(&changes[0].backup)).unwrap(), original);
        assert!(!path.exists());
        assert_eq!(lib.find_track_by_path(&dest), Some(id));
        assert_eq!(lib.stats_for(&dest), Some((0, 90)));
        assert_eq!(lib.track(id).unwrap().album_id, Some(album));
        assert_eq!(lib.track(id).unwrap().format, Format::Flac);
        assert_eq!(fs::read_dir(music).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
