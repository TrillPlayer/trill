//! Crash-recoverable replacement of one music file. The job receipt precedes
//! the rename. Completed normal writes update the index from the same patch.
use super::{
    Server,
    enrich::Patch,
    jobs::{Policy, Result},
};
use crate::library::{
    Kind,
    scan::{self, RawTrack},
    tagedit,
};
use rusqlite::params;
use std::io::{Read, Write};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub fn stamp(path: &Path) -> Result<(u64, i64)> {
    let m = path.symlink_metadata()?;
    if !m.is_file() {
        return Err("Expected a regular file".into());
    }
    Ok((m.len(), m.mtime() * 1_000_000_000 + m.mtime_nsec()))
}
pub fn validate(s: &Server, id: u32, path: &Path) -> Result<()> {
    if path.canonicalize()? != path
        || !super::roots(s)
            .iter()
            .any(|(root, k)| *k == Kind::Music && path.starts_with(root))
        || !s
            .lib
            .track(id)
            .is_some_and(|t| t.kind == Kind::Music && t.path == path)
    {
        return Err("Track moved or no longer in a music root".into());
    }
    Ok(())
}
pub fn checked(p: &Path, raw: &RawTrack, patch: &Patch) -> Result<()> {
    let m = p.metadata()?;
    let actual = scan::read_file(p, m.len(), m.mtime());
    if actual.duration_ms == 0
        || raw.title != actual.title
        || raw.artists != actual.artists
        || raw.album != actual.album
        || raw.genres != actual.genres
        || raw.track_no != actual.track_no
        || raw.disc != actual.disc
        || raw.year != actual.year
        || raw.album_artists != actual.album_artists
        || raw.explicit != actual.explicit
        || patch.analysis.as_ref().is_some_and(|a| {
            actual.analysis.uuid != a.uuid
                || actual.analysis.model != a.model
                || actual.analysis.energy != a.energy
        })
    {
        return Err("Staged tags differ from the plan".into());
    }
    Ok(())
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn copy(p: &Path, file: &mut fs::File, limit: u32) -> Result<()> {
    let mut source = fs::File::open(p)?;
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        if limit > 0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(
                n as f64 / (1048576. * limit as f64),
            ))
        }
    }
    Ok(())
}
pub fn apply(
    s: &Server,
    id: u32,
    path: &Path,
    old: (u64, i64),
    patch: &Patch,
    policy: &Policy,
    action: &str,
) -> Result<()> {
    validate(s, id, path)?;
    let original = path.symlink_metadata()?;
    if stamp(path)? != old {
        return Err("Source changed since preview".into());
    }
    let mut raw = scan::read_file(path, old.0, original.mtime());
    if raw.duration_ms == 0 {
        return Err("Unreadable music file".into());
    }
    raw.id = Some(id);
    raw.kind = Some(Kind::Music);
    raw.added = s
        .lib
        .db
        .read(|c| c.query_row("SELECT added FROM tracks WHERE id=?", [id], |r| r.get(0)))?;
    let mut temp = None;
    let mut backup = None;
    let mut undo = None;
    if action != "remove" && action != "undo" {
        patch.apply(&mut raw);
    }
    if action == "write" {
        if super::statvfs(path)
            .is_some_and(|(_, free, _)| free < old.0.saturating_add(16 * 1024 * 1024))
        {
            return Err("No space left to stage this file".into());
        }
        if original.nlink() != 1 || original.mode() & 0o7000 != 0 {
            return Err("Shared file or special permissions".into());
        }
        let ext = path
            .extension()
            .and_then(|x| x.to_str())
            .ok_or("Unknown extension")?;
        if !matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp3" | "flac" | "m4a" | "mp4" | "ogg" | "opus"
        ) {
            return Err("Preview only for this format".into());
        }
        let tmp = path.with_file_name(format!(".medic-{}.{ext}", super::enrich::new_id()));
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        temp = Some(Temp(tmp.clone()));
        copy(path, &mut out, policy.mib_s)?;
        drop(out);
        tagedit::write_staged(&tmp, &patch.tags(), patch.analysis.as_ref())?;
        if policy.verify != "none" {
            checked(&tmp, &raw, patch)?;
        }
        if policy.verify == "audio" {
            let check = |p: &Path| decode(p, raw.channels);
            if check(path)? != check(&tmp)? {
                return Err("The audio changed".into());
            }
        }
        let file = fs::File::open(&tmp)?;
        if file.metadata()?.uid() != original.uid() {
            return Err("Cannot retain the file owner".into());
        }
        if file.metadata()?.gid() != original.gid() {
            std::os::unix::fs::fchown(&file, None, Some(original.gid()))?;
        }
        file.set_permissions(original.permissions())?;
        file.sync_all()?;
        if policy.backup {
            backup = Some(path.with_file_name(format!(".medic-{}.bak", super::enrich::new_id())));
        }
    } else if action == "undo" {
        let saved = s.lib.db.read(|c| {
            c.query_row("SELECT backup FROM medic_work WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })
        })?;
        let saved = PathBuf::from(saved);
        if saved.parent() != path.parent()
            || !saved
                .file_name()
                .is_some_and(|f| f.to_string_lossy().starts_with(".medic-"))
            || !saved.symlink_metadata()?.is_file()
        {
            return Err("Original unavailable".into());
        }
        undo = Some(saved);
    }
    let _lock = s.scan.file_changes.lock();
    validate(s, id, path)?;
    if stamp(path)? != old || original.ino() != path.symlink_metadata()?.ino() {
        return Err("File changed during processing".into());
    }
    let key = path.to_string_lossy();
    if let Some(stage) = temp.as_ref().map(|t| &t.0).or(undo.as_ref()) {
        let (size, ns) = stamp(stage)?;
        s.lib.db.write(|c|c.execute("UPDATE medic_work SET status='publishing',stage_ns=?,stage_size=?,backup=? WHERE id=?",params![ns,size as i64,backup.as_ref().map(|p|p.to_string_lossy()),id]))?;
        if let Some(b) = &backup {
            fs::hard_link(path, b)?;
        }
        if let Err(e) = fs::rename(stage, path) {
            if let Some(b) = backup {
                let _ = fs::remove_file(b);
            }
            return Err(e.into());
        }
        fs::File::open(path.parent().unwrap())?.sync_all()?;
        raw.size = size;
        raw.mtime = ns / 1_000_000_000;
    }
    let state = if action == "accept" {
        "accepted"
    } else {
        "done"
    };
    let (size, ns) = stamp(path)?;
    // An album edit still on its way to this file is laid over it again.
    let edit_waiting = crate::library::tagqueue::waiting(&s.lib, path);
    let features_only = patch.title.is_none()
        && patch.artist.is_none()
        && patch.album.is_none()
        && patch.track.is_none()
        && patch.disc.is_none()
        && undo.is_none()
        && edit_waiting.is_none();
    s.lib.db.write(|db| {
        let c = db.transaction()?;
        if action == "accept" {
            c.execute(
                "INSERT OR REPLACE INTO medic_layers VALUES(?,?,?,?)",
                params![key, size as i64, ns, serde_json::to_string(patch).unwrap()],
            )?;
        } else {
            c.execute("DELETE FROM medic_layers WHERE path=?", [&key])?;
        }
        if features_only {
            crate::library::analysis::update_features(&c, id, &raw, patch.genre.is_some())?;
        }
        c.commit()
    })?;
    if features_only {
        s.lib.bump_generation();
        s.invalidate_views();
    } else if undo.is_some() {
        if !scan::refresh(&s.lib, &super::roots(s), &[path.to_owned()]) {
            return Err("Could not index restored original".into());
        }
        s.invalidate_views();
    } else {
        s.lib
            .db
            .write(|c| scan::apply(c, &super::roots(s), vec![raw], &[]))?;
        s.lib.bump_generation();
        s.invalidate_views();
    }
    if temp.is_some() || undo.is_some() {
        tagedit::remember_write(path);
    }
    s.lib.db.write(|c| {
        c.execute(
            "UPDATE medic_work SET status=?,size=?,ns=?,changed=unixepoch(),reason=NULL WHERE id=?",
            params![state, size as i64, ns, id],
        )
    })?;
    Ok(())
}
#[test]
#[ignore = "uses local scratch copies"]
fn portable() {
    let root = std::env::var("TRILL_ANALYSIS_FIXTURES").unwrap();
    let mut errors = vec![];
    for name in ["16550.mp3", "12223.flac", "1527.m4a"] {
        let src = Path::new(&root).join(name);
        let mut raw = scan::read_file(&src, src.metadata().unwrap().len(), 0);
        let p = Temp(src.with_file_name(format!(".test-{name}")));
        fs::copy(src, &p.0).unwrap();
        raw.analysis.uuid = Some(super::enrich::new_id());
        raw.analysis.energy = Some(0.615);
        let patch = Patch {
            analysis: Some(raw.analysis.clone()),
            ..Default::default()
        };
        tagedit::write_staged(&p.0, &patch.tags(), patch.analysis.as_ref()).unwrap();
        let r = scan::read_file(&p.0, p.0.metadata().unwrap().len(), 0);
        if r.analysis != raw.analysis || checked(&p.0, &raw, &patch).is_err() {
            errors.push((name, r.analysis));
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
}

// Hash unscaled 64-bit floating-point PCM so low bits of 24/32-bit sources
// (and fractional values in float WAVs) cannot disappear in the comparison.
// Count frames from the same pipe, with bounded memory even for long books.
// Any damaged packet fails the check.
fn decode(path: &Path, channels: u8) -> std::io::Result<(u64, String)> {
    use crate::audio::job::{Input, Job, Output};
    use sha2::{Digest, Sha256};
    use std::io::Error;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
    let spec = serde_json::to_string(&Job { input: Input::File { ext }, output: Output::F64, seek_ms: 0, sound: None, strict: true }).map_err(Error::other)?;
    let (mut cmd, input) = crate::media_worker::decoder(&crate::media_worker::exe()?, path)?;
    let mut child = cmd.arg("--audio-job").arg(spec).arg(input).stdout(std::process::Stdio::piped()).spawn()?;
    let mut digest = Sha256::new();
    let mut pipe = child.stdout.take().unwrap();
    let bytes = (|| -> std::io::Result<u64> {
        let mut bytes = 0;
        let mut buf = [0; 65536];
        loop {
            let n = pipe.read(&mut buf)?;
            if n == 0 {
                return Ok(bytes);
            }
            digest.update(&buf[..n]);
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
    Ok((bytes / stride, digest.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}
