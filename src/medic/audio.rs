//! Opt-in audio compression. The regular check only reads the index. A
//! conversion is scoped to the files the admin actually reviewed.
use super::{Finding, Item, Report, Song, album_item, format_name, human};
use crate::library::{Format, Library};
use crate::server::Server;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::Ordering};

pub(super) mod convert;

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Song {
    fn codec(&self) -> Format {
        Format::from_u8(self.format)
    }

    fn kbps(&self) -> i64 {
        if self.bitrate > 0 { self.bitrate } else { self.size.saturating_mul(8) / self.duration_ms.max(1) }
    }

    // Artwork and tags travel with the new audio. Don't count them as savings.
    fn audio_bytes(&self) -> u64 {
        let payload = self.kbps().saturating_mul(self.duration_ms) / 8;
        payload.min(self.size) as u64
    }

    // Broad planning ranges, not a prediction of how a particular recording
    // will compress. Already-compressed lossless tracks may save nothing.
    fn flac_savings(&self) -> [u64; 2] {
        let percent = match self.codec() {
            Format::Wav | Format::Aiff if self.book => [40, 65],
            Format::Wav | Format::Aiff => [25, 50],
            Format::Flac => [0, 3],
            codec if codec.lossless() => [0, 5],
            _ => return [0, 0],
        };
        percent.map(|p| (self.audio_bytes() / 100) * p)
    }

    fn candidate(&self) -> bool {
        if self.duration_ms <= 0 || self.size <= 0 || self.codec() == Format::Other {
            return false;
        }
        let kbps = self.kbps();
        if self.book {
            return kbps > 144;
        }
        if !self.codec().lossless() {
            return kbps > 352;
        }
        // High resolution can be expensive even when compressed well.
        // Also catch lossless files still close to their raw PCM size.
        let pcm = self.rate as i64 * self.channels as i64 * self.bits as i64;
        matches!(self.codec(), Format::Wav | Format::Aiff) || kbps >= 1200 || (pcm > 0 && kbps >= 400 && kbps * 1000 >= pcm * 85 / 100)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Review {
    fingerprint: String,
    files: usize,
    lossless: usize,
    bytes: u64,
    #[serde(default)]
    audio_bytes: u64,
    #[serde(default)]
    flac_savings: Option<[u64; 2]>,
    duration_ms: u64,
}

fn review(songs: &[Song]) -> Option<(Review, Vec<&Song>)> {
    let mut files: Vec<_> = songs.iter().filter(|s| s.candidate()).collect();
    let bytes = files.iter().map(|s| s.size as u64).sum();
    if bytes < 20_000_000 {
        return None;
    }
    files.sort_by_key(|s| &s.path);
    let mut hash = Sha256::new();
    let mut flac_savings = [0, 0];
    for s in &files {
        let [low, high] = s.flac_savings();
        flac_savings[0] += low;
        flac_savings[1] += high;
        hash.update(s.path.as_os_str().as_encoded_bytes());
        hash.update([0, s.book as u8, s.format]);
        hash.update(s.size.to_le_bytes());
        hash.update(s.mtime.to_le_bytes());
        hash.update(s.duration_ms.to_le_bytes());
    }
    Some((
        Review {
            fingerprint: hex(hash),
            files: files.len(),
            lossless: files.iter().filter(|s| s.codec().lossless()).count(),
            bytes,
            audio_bytes: files.iter().map(|s| s.audio_bytes()).sum(),
            flac_savings: Some(flac_savings),
            duration_ms: files.iter().map(|s| s.duration_ms as u64).sum(),
        },
        files,
    ))
}

pub(super) fn findings(lib: &Library, songs: &HashMap<u32, Vec<Song>>, report: &mut Report) {
    let kept: HashSet<String> = lib
        .db
        .read(|c| {
            let mut st = c.prepare("SELECT key FROM settings WHERE key GLOB 'medic.keep.*'")?;
            st.query_map([], |r| r.get(0))?.collect()
        })
        .unwrap_or_default();
    let mut groups: [Vec<Item>; 3] = Default::default();
    for (&id, tracks) in songs {
        let Some((review, files)) = review(tracks) else { continue };
        let mut formats: Vec<_> = files.iter().map(|s| format_name(s.format)).collect();
        formats.sort_unstable();
        formats.dedup();
        let rate = files.iter().map(|s| s.kbps() * s.duration_ms).sum::<i64>() / review.duration_ms as i64;
        let first = files[0];
        let resolution = if first.bits > 0 && files.iter().all(|s| (s.rate, s.bits) == (first.rate, first.bits)) {
            format!(" · {}-bit / {} kHz", first.bits, first.rate as f32 / 1000.)
        } else {
            String::new()
        };
        let count = if tracks.len() == 1 { "1 file".into() } else { format!("{} of {} files", review.files, tracks.len()) };
        let note = format!("{} · {} · {rate} kbps{resolution} · {count}", human(review.bytes), formats.join(" + "));
        let mut item = album_item(lib, id, note);
        let group = if kept.contains(&format!("medic.keep.{}", review.fingerprint)) { 2 } else { usize::from(item.book) };
        item.audio = Some(review);
        groups[group].push(item);
    }
    if groups[0].is_empty() && groups[1].is_empty() {
        report.passed.push("No large audio files awaiting review".into());
    }
    let labels = [
        (
            "large_music",
            "High-bitrate music",
            "These files use at least 1,200 kbps, use little or no compression, or exceed 352 kbps in a lossy format. High resolution may be intentional.",
        ),
        (
            "large_books",
            "High-bitrate audiobooks",
            "Speech above 144 kbps can often use less space. Keep stereo for dramatisations and books with music.",
        ),
        ("kept_audio", "Audio you chose to keep", "Trill leaves these files alone. Review them again to change your choice."),
    ];
    for ((id, label, explain), mut items) in labels.into_iter().zip(groups) {
        if items.is_empty() {
            continue;
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.audio.as_ref().unwrap().bytes));
        let bytes = items.iter().map(|i| i.audio.as_ref().unwrap().bytes).sum();
        report.findings.push(Finding {
            id: id.into(),
            severity: if id == "kept_audio" { "info" } else { "tidy" }.into(),
            title: format!("{label} · {}", human(bytes)),
            explain: explain.into(),
            total: items.len(),
            items: items.into_iter().take(super::MAX_ITEMS).collect(),
            actions: vec![],
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Choice {
    Keep,
    Review,
    Flac,
    Mp3,
    Speech,
    Drama,
}

#[derive(Deserialize)]
pub struct Request {
    action: Choice,
    fingerprint: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Status {
    running: bool,
    title: String,
    total: usize,
    message: String,
    error: bool,
    checks: Vec<convert::Check>,
}

static JOB: Mutex<Option<Status>> = Mutex::new(None);

pub fn status() -> Option<Status> {
    let mut job = JOB.lock();
    if job.is_none() {
        *job = crate::toplists::report("medic.audio").and_then(|s| serde_json::from_str(&s).ok());
    }
    job.clone()
}

pub fn start(server: Arc<Server>, user: Option<crate::users::User>, id: u32, request: Request) -> Result<String, String> {
    if super::RUNNING.swap(true, Ordering::SeqCst) {
        return Err("A library check is running. Try again when it finishes.".into());
    }
    match prepare(&server, id, request, user) {
        Ok(None) => Ok("Checking audio in the background".into()),
        Ok(Some(message)) => {
            super::finish_check(server);
            Ok(message)
        }
        Err(error) => {
            super::RUNNING.store(false, Ordering::SeqCst);
            Err(error)
        }
    }
}

// A keep or review is immediate. For conversions the worker owns the
// Medic until it has published the results and refreshed the report.
fn prepare(server: &Arc<Server>, id: u32, request: Request, user: Option<crate::users::User>) -> Result<Option<String>, String> {
    let lib = &server.lib;
    let stale = "The release changed. Check the library again before choosing.";
    let title = lib.album(id).ok_or(stale)?.title;
    let songs = super::songs_for(lib, Some(id)).remove(&id).ok_or(stale)?;
    let (info, files) = review(&songs).ok_or(stale)?;
    if info.fingerprint != request.fingerprint {
        return Err(stale.into());
    }
    let key = format!("medic.keep.{}", info.fingerprint);
    let action = request.action;
    if matches!(action, Choice::Keep | Choice::Review) {
        let (sql, message) = if action == Choice::Keep {
            ("INSERT OR REPLACE INTO settings(key, value) VALUES(?1, '1')", "Kept the original audio")
        } else {
            ("DELETE FROM settings WHERE key = ?1", "Back on the review list")
        };
        lib.db.write(|c| c.execute(sql, [key])).map_err(|e| e.to_string())?;
        server.audit("medic.audio", user.as_ref(), None, format!("{title} · {message}"));
        return Ok(Some(message.into()));
    }
    if lib.db.get_setting(&key).is_some() {
        return Err("Choose Review again first".into());
    }
    let book = files[0].book;
    if (action == Choice::Flac && info.lossless == 0)
        || (action == Choice::Mp3 && book)
        || (matches!(action, Choice::Speech | Choice::Drama) && !book)
    {
        return Err("This format is unavailable for that release".into());
    }
    let mut songs = songs;
    songs.retain(|s| s.candidate() && (action != Choice::Flac || s.codec().lossless()));
    songs.sort_by_key(|s| (s.disc, s.track));
    *JOB.lock() =
        Some(Status { running: true, title: title.clone(), total: songs.len(), message: "Preparing files…".into(), ..Default::default() });
    let server = server.clone();
    tokio::task::spawn_blocking(move || {
        let result = convert::run(&server, id, &songs, action);
        let status = {
            let mut job = JOB.lock();
            let job = job.as_mut().unwrap();
            job.running = false;
            job.error = result.is_err();
            job.message = result.unwrap_or_else(|e| e);
            job.clone()
        };
        server.audit("medic.audio", user.as_ref(), None, format!("{title} · {action:?} · {}", status.message));
        if let Ok(json) = serde_json::to_string(&status) {
            crate::toplists::keep_report("medic.audio", &json);
        }
        super::finish_check(server);
    });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(format: Format, bitrate: i64, book: bool) -> Song {
        Song { format: format as u8, bitrate, book, rate: 44100, channels: 2, bits: 16, size: 40_000_000, duration_ms: 240_000, ..Default::default() }
    }

    #[test]
    fn flags_high_rates_and_poor_compression_without_touching_normal_tracks() {
        assert!(!track(Format::Flac, 950, false).candidate());
        assert!(!track(Format::Mp3, 320, false).candidate());
        assert!(!track(Format::Aac, 128, true).candidate());
        assert!(track(Format::Mp3, 160, true).candidate());
        assert!(track(Format::Wav, 705, false).candidate());
        assert!(track(Format::Flac, 1500, false).candidate());
        let mut mono = track(Format::Flac, 680, false);
        mono.channels = 1;
        assert!(mono.candidate());
        mono.duration_ms = 0;
        assert!(!mono.candidate());
        mono.duration_ms = 3000;
        mono.size = 255000;
        assert!(review(&[mono]).is_none());
    }

    #[test]
    fn estimates_use_only_indexed_audio_and_exclude_lossy_files_from_flac() {
        let mut wav = track(Format::Wav, 1411, false);
        wav.size = 50_000_000;
        assert_eq!(wav.audio_bytes(), 42_330_000);
        assert_eq!(wav.flac_savings(), [10_582_500, 21_165_000]);
        wav.book = true;
        let tracks = [wav, track(Format::Flac, 800, true), track(Format::Mp3, 320, true), track(Format::Aac, 96, true)];
        let (info, _) = review(&tracks).unwrap();
        assert_eq!(info.files, 3);
        assert_eq!(info.flac_savings, Some([16_932_000, 28_234_500]));
        assert_eq!(info.audio_bytes, 75_930_000);
    }

    #[test]
    fn mixed_release_scopes_and_binds_choices_to_reviewed_files() {
        let mut tracks = [track(Format::Flac, 720, true), track(Format::Mp3, 96, true), track(Format::Aac, 192, true)];
        for (i, song) in tracks.iter_mut().enumerate() {
            song.path = format!("file-{i}").into();
        }
        let (info, _) = review(&tracks).unwrap();
        assert_eq!((info.files, info.lossless, info.bytes), (2, 1, 80_000_000));
        tracks.reverse();
        assert_eq!(info.fingerprint, review(&tracks).unwrap().0.fingerprint);
        tracks[0].mtime += 1;
        assert_ne!(info.fingerprint, review(&tracks).unwrap().0.fingerprint);
    }
}
