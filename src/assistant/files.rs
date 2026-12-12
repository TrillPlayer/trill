//! File tools for agents: look inside a library folder, rename a file, and
//! move unwanted files (stray duplicates, junk) out of the library.
//!
//! Safety:
//! - Only files inside the music and audiobook folders, reached without
//!   symlinks, and never folders.
//! - Nothing is deleted. Removed files go to a dated batch in the
//!   removed-albums folder, with a manifest, and a batch can be put back.
//! - A song can only be removed as a duplicate: the caller names the copy
//!   that stays, which must exist, be staying, and be the same length.
//! - At most 200 files a call; renames never overwrite or change a format.
//! - Every change is in the audit log (as a tool call), and the library rescans afterwards.

use crate::library::Format;
use crate::server::Server;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const MAX_FILES: usize = 200;
/// Hashing a folder reads at most this much.
const MAX_HASH_BYTES: u64 = 8 << 30;
const MANIFEST: &str = "trill-removed.json";

fn roots(server: &Server) -> Vec<PathBuf> {
    crate::intake::folder_paths(server).map(|(p, _)| p.canonicalize().unwrap_or_else(|_| p.to_owned())).collect()
}

fn is_audio(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).and_then(Format::from_ext).is_some()
}

/// A path inside a library folder: absolute, or relative to the first
/// library folder. It must exist and be reached without symlinks.
fn inside(server: &Server, raw: &str) -> Result<(PathBuf, PathBuf), String> {
    let roots = roots(server);
    let given = Path::new(raw.trim());
    if given.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{raw}: no \"..\" in paths"));
    }
    let joined = if given.is_absolute() { given.to_path_buf() } else { roots.first().ok_or("No library folders")?.join(given) };
    let real = joined.canonicalize().map_err(|e| format!("{raw}: {e}"))?;
    if real != joined {
        return Err(format!("{raw}: reached through a symlink, or not written in full"));
    }
    let root = roots.iter().find(|r| real.starts_with(r) && real != **r).ok_or_else(|| format!("{raw}: not inside a library folder"))?;
    Ok((real.clone(), root.clone()))
}

/// For a path that doesn't exist yet: its folder must be inside the library.
fn inside_new(server: &Server, raw: &str) -> Result<PathBuf, String> {
    let given = Path::new(raw.trim());
    if given.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{raw}: no \"..\" in paths"));
    }
    let name = given.file_name().ok_or_else(|| format!("{raw}: no file name"))?;
    let parent = given.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| format!("{raw}: give the folder too"))?;
    let (dir, _) = inside(server, &parent.to_string_lossy())?;
    if !dir.is_dir() {
        return Err(format!("{}: not a folder", dir.display()));
    }
    Ok(dir.join(name))
}

fn regular_file(path: &Path) -> Result<std::fs::Metadata, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{}: not a file (folders and links can't be changed)", path.display()));
    }
    Ok(meta)
}

fn sha256(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Length and tags of an audio file.
fn audio_info(path: &Path) -> Value {
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::Accessor;
    let Ok(tf) = lofty::read_from_path(path) else { return json!({"unreadable": true}) };
    let secs = tf.properties().duration().as_secs_f64();
    let tag = tf.primary_tag().or_else(|| tf.first_tag());
    json!({
        "seconds": (secs * 10.0).round() / 10.0,
        "bitrate_kbps": tf.properties().audio_bitrate(),
        "title": tag.and_then(|t| t.title().map(|s| s.to_string())),
        "artist": tag.and_then(|t| t.artist().map(|s| s.to_string())),
        "album": tag.and_then(|t| t.album().map(|s| s.to_string())),
        "track": tag.and_then(|t| t.track()),
        "disc": tag.and_then(|t| t.disk()),
    })
}

fn seconds(path: &Path) -> Option<f64> {
    use lofty::file::AudioFile;
    lofty::read_from_path(path).ok().map(|tf| tf.properties().duration().as_secs_f64())
}

pub fn list_folder(server: &Server, args: &Value) -> Result<Value, String> {
    let raw = args["path"].as_str().unwrap_or("");
    let (dir, root) = if raw.trim().is_empty() {
        return Ok(json!({"library_folders": roots(server)}));
    } else { inside(server, raw)? };
    if !dir.is_dir() {
        return Err(format!("{}: not a folder", dir.display()));
    }
    let hash = args["hashes"].as_bool().unwrap_or(false);
    let mut entries: Vec<_> = std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut hashed = 0u64;
    let mut out = vec![];
    let mut by_hash: HashMap<String, Vec<String>> = HashMap::new();
    for e in entries.iter().take(1000) {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() {
            out.push(json!({"name": name, "kind": "folder"}));
            continue;
        }
        if !meta.is_file() {
            out.push(json!({"name": name, "kind": "link"}));
            continue;
        }
        let mut item = json!({"name": name, "kind": "file", "bytes": meta.len(),
            "modified": meta.modified().ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())});
        if is_audio(&path) {
            item["audio"] = audio_info(&path);
        }
        if hash && hashed + meta.len() <= MAX_HASH_BYTES {
            hashed += meta.len();
            if let Some(h) = sha256(&path) {
                by_hash.entry(h.clone()).or_default().push(name.clone());
                item["sha256"] = json!(h);
            }
        }
        out.push(item);
    }
    let identical: Vec<_> = by_hash.into_values().filter(|v| v.len() > 1).collect();
    Ok(json!({"folder": dir, "library_folder": root, "entries": out, "more": entries.len() > 1000,
        "identical_files": if hash { json!(identical) } else { Value::Null }}))
}

/// Move files out of the library into a dated batch in the removed-albums folder.
pub fn remove_files(server: &Arc<Server>, args: &Value) -> Result<Value, String> {
    let reason = args["reason"].as_str().map(str::trim).filter(|r| !r.is_empty()).ok_or("Say why (reason)")?;
    let paths: Vec<&str> = args["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if paths.is_empty() { return Err("No paths given".into()); }
    if paths.len() > MAX_FILES { return Err(format!("At most {MAX_FILES} files at a time")); }
    let keep: HashMap<String, String> = args["keep"].as_object().into_iter().flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
    // Check everything before moving anything.
    let mut plan = vec![];
    let mut going = HashSet::new();
    for raw in &paths {
        let (path, root) = inside(server, raw)?;
        regular_file(&path)?;
        if !going.insert(path.clone()) { return Err(format!("{raw} is listed twice")); }
        plan.push((raw.to_string(), path, root));
    }
    for (raw, path, _) in &plan {
        if !is_audio(path) { continue; }
        let kept_raw = keep.get(raw).ok_or_else(|| format!(
            "{raw} is a song: it can only be removed as a duplicate. Name the copy that stays in keep (\"{raw}\": \"<path of the copy>\")."))?;
        let (kept, _) = inside(server, kept_raw)?;
        regular_file(&kept)?;
        if going.contains(&kept) { return Err(format!("{kept_raw}, the copy {raw} duplicates, is being removed too")); }
        if !is_audio(&kept) { return Err(format!("{kept_raw} isn't a song")); }
        let (a, b) = (seconds(path), seconds(&kept));
        match (a, b) {
            (Some(a), Some(b)) if (a - b).abs() <= 2.0 => {}
            (Some(a), Some(b)) => return Err(format!("{raw} ({a:.0} s) and {kept_raw} ({b:.0} s) aren't the same length, so aren't duplicates")),
            _ => return Err(format!("Couldn't read the length of {raw} or {kept_raw}")),
        }
    }
    let slug: String = reason.chars().map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' }).collect::<String>()
        .split_whitespace().take(6).collect::<Vec<_>>().join(" ");
    let batch_name = format!("{} agent {}", chrono::Local::now().format("%Y-%m-%d %H%M%S"), slug);
    let batch = server.cfg.deleted_albums_dir().join(&batch_name);
    std::fs::create_dir_all(server.cfg.deleted_albums_dir()).map_err(|e| e.to_string())?;
    std::fs::create_dir(&batch).map_err(|e| e.to_string())?;
    let mut moved = vec![];
    let mut failed = None;
    for (raw, path, root) in &plan {
        let rel = path.strip_prefix(root).unwrap_or(path);
        let to = batch.join(root.file_name().unwrap_or_default()).join(rel);
        match crate::library::removal::move_file(path, &to) {
            Ok(()) => moved.push(json!({"from": path, "to": to})),
            Err(e) => { failed = Some(format!("{raw}: {e}")); break; }
        }
    }
    if !moved.is_empty() {
        let manifest = json!({"reason": reason, "at": chrono::Local::now().to_rfc3339(), "files": moved});
        let _ = std::fs::write(batch.join(MANIFEST), serde_json::to_vec_pretty(&manifest).unwrap_or_default());
        server.rescan(false);
    }
    Ok(json!({"moved": moved.len(), "batch": batch_name, "stopped_at": failed,
        "note": "Moved to the removed-albums folder, not deleted. restore_files with this batch puts them back."}))
}

/// Put a batch back where it came from, skipping any file whose place is taken.
pub fn restore_files(server: &Arc<Server>, args: &Value) -> Result<Value, String> {
    let name = args["batch"].as_str().map(str::trim).filter(|b| !b.is_empty()).ok_or("Which batch?")?;
    if name.contains('/') || name.contains("..") { return Err("Give the batch's name only".into()); }
    let batch = server.cfg.deleted_albums_dir().join(name);
    use crate::library::removal::{plain_descendant, read_manifest};
    if !plain_descendant(&server.cfg.deleted_albums_dir(), &batch) { return Err("Invalid batch folder".into()); }
    let manifest: Value = serde_json::from_slice(&read_manifest(&batch.join(MANIFEST))?).map_err(|e| e.to_string())?;
    let roots = roots(server);
    let (mut back, mut skipped) = (0, vec![]);
    for f in manifest["files"].as_array().into_iter().flatten() {
        let (Some(from), Some(to)) = (f["from"].as_str().map(PathBuf::from), f["to"].as_str().map(PathBuf::from)) else { continue };
        if !plain_descendant(&batch, &to) || !roots.iter().any(|r| plain_descendant(r, &from)) || !to.is_file() {
            skipped.push(json!({"file": from, "why": "not in the batch any more"}));
            continue;
        }
        match crate::library::removal::move_file(&to, &from) {
            Ok(()) => back += 1,
            Err(e) => skipped.push(json!({"file": from, "why": e.to_string()})),
        }
    }
    if back > 0 {
        server.rescan(false);
    }
    Ok(json!({"restored": back, "skipped": skipped}))
}

pub fn rename_file(server: &Arc<Server>, args: &Value) -> Result<Value, String> {
    let (from, _) = inside(server, args["from"].as_str().unwrap_or(""))?;
    regular_file(&from)?;
    let to = inside_new(server, args["to"].as_str().unwrap_or(""))?;
    if to.symlink_metadata().is_ok() { return Err(format!("{} already exists", to.display())); }
    let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_lowercase());
    if ext(&from) != ext(&to) { return Err("A rename can't change the file's type (its extension)".into()); }
    crate::library::removal::move_file(&from, &to).map_err(|e| e.to_string())?;
    // Lyrics beside a song follow it.
    let mut moved_lyrics = false;
    if is_audio(&from) {
        let (lrc, new_lrc) = (from.with_extension("lrc"), to.with_extension("lrc"));
        if lrc.is_file() && new_lrc.symlink_metadata().is_err() {
            moved_lyrics = crate::library::removal::move_file(&lrc, &new_lrc).is_ok();
        }
    }
    server.rescan(false);
    Ok(json!({"renamed": {"from": from, "to": to}, "lyrics_moved_too": moved_lyrics}))
}
