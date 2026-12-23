//! Changing settings in the config file from inside Trill: the web UI's
//! settings pages and the setup wizard both come through here.
//!
//! The file stays the one source of truth. Edits are made in place with
//! `toml_edit`, so comments, ordering and layout survive. Every edit is
//! checked before anything is written: the setting must be one Trill knows,
//! must not be fixed by a command-line flag, and the edited file must parse
//! as a config without new problems. The previous file is kept as a backup
//! beside it, and the new one replaces it atomically (write, sync, rename).
//!
//! The running server reads its config once, at start. Callers decide what
//! they can apply straight away; [`applies_live`] lists the settings Trill
//! picks up without a restart.

use super::{known_settings, parse, MOVED};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, Value};

/// How many earlier copies of the file to keep (`<file>.bak-<unix time>`).
const BACKUPS: usize = 10;

/// Settings the running server applies as soon as they're saved. Everything
/// else is saved and takes effect when Trill restarts.
const LIVE: &[&str] = &["lyrics.explicit_words", "announce.piper", "announce.voice", "announce.speaker", "announce.speed", "announce.chime"];

/// Edits are written one at a time.
static WRITING: Mutex<()> = Mutex::new(());

/// What a successful save did.
#[derive(Debug, Serialize, PartialEq)]
pub struct Saved {
    /// The settings whose value actually changed.
    pub changed: Vec<String>,
    /// Some changed setting only takes effect after a restart.
    pub restart: bool,
    /// The copy of the file as it was before, if anything changed.
    pub backup: Option<PathBuf>,
}

/// Whether the running server applies `key` without a restart.
pub fn applies_live(key: &str) -> bool {
    LIVE.contains(&key)
}

/// Set one setting (see [`set_many`]). For the setup wizard; the web
/// settings page saves several at once.
#[allow(dead_code)]
pub fn set(file: &Path, key: &str, value: Json, overridden: &[&str]) -> Result<Saved, String> {
    set_many(file, &[(key.to_string(), value)], overridden)
}

/// Set several settings in the config file at `file` in one write: all of
/// them are saved, or none are.
///
/// `key` is a dotted path such as `library.music_dirs`. `value` is a JSON
/// string, number, boolean or array of those; `null` removes the setting
/// from the file so its default applies. `overridden` is the list of
/// settings fixed by command-line flags (`Config::overridden`), which are
/// refused with a message naming the flag.
pub fn set_many(file: &Path, edits: &[(String, Json)], overridden: &[&str]) -> Result<Saved, String> {
    let _writing = WRITING.lock();
    let before = std::fs::read_to_string(file).map_err(|e| format!("Can't read {}: {e}", file.display()))?;
    let after = edit_text(&before, edits, overridden)?;
    let (old, _) = parse(&before).map_err(|e| format!("{} doesn't parse now, so it wasn't changed: {e}", file.display()))?;
    let (new, _) = parse(&after).map_err(|e| format!("That would break the config file: {e}"))?;
    if let Some(w) = new.warnings.iter().find(|w| !old.warnings.contains(w)) {
        return Err(w.clone());
    }
    let old_json = serde_json::to_value(&old).map_err(|e| e.to_string())?;
    let new_json = serde_json::to_value(&new).map_err(|e| e.to_string())?;
    let changed: Vec<String> = edits.iter().map(|(k, _)| k.clone())
        .filter(|k| pointer(&old_json, k) != pointer(&new_json, k)).collect();
    if changed.is_empty() || after == before {
        return Ok(Saved { changed: vec![], restart: false, backup: None });
    }
    let backup = write(file, &before, &after)?;
    let restart = changed.iter().any(|k| !applies_live(k));
    Ok(Saved { changed, restart, backup: Some(backup) })
}

/// The edited file's text, without touching the disk.
pub fn edit_text(text: &str, edits: &[(String, Json)], overridden: &[&str]) -> Result<String, String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("The config file doesn't parse: {e}"))?;
    let known = known_settings();
    for (key, value) in edits {
        if !known.iter().any(|k| k == key) {
            return Err(format!("Unknown setting \"{key}\""));
        }
        if overridden.contains(&key.as_str()) {
            return Err(format!("{key} is set by {} when Trill starts, so it can't be changed here", flag(key)));
        }
        // An old name for this setting would be ignored once the new one is set.
        for (old, new) in MOVED {
            if new == key {
                remove(&mut doc, old);
            }
        }
        match value {
            Json::Null => remove(&mut doc, key),
            v => put(&mut doc, key, to_toml(key, v)?),
        }
    }
    Ok(doc.to_string())
}

/// The command-line flag that fixes `key`.
pub fn flag(key: &str) -> &'static str {
    match key {
        "library.music_dirs" => "--music",
        "library.audiobook_dirs" => "--audiobooks",
        "data_dir" => "--data-dir",
        "network.http_port" => "--http-port",
        "network.cli_port" => "--cli-port",
        "network.slimproto_port" => "--slimproto-port",
        "name" => "--name",
        "network.bind" => "--bind",
        _ => "a command-line flag",
    }
}

fn to_toml(key: &str, v: &Json) -> Result<Value, String> {
    Ok(match v {
        Json::Bool(b) => (*b).into(),
        Json::String(s) => s.as_str().into(),
        Json::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().ok_or_else(|| format!("{key}: {n} isn't a number Trill can store"))?.into(),
        },
        Json::Array(items) => {
            let mut a = toml_edit::Array::new();
            for item in items {
                a.push(to_toml(key, item)?);
            }
            Value::Array(a)
        }
        Json::Null | Json::Object(_) => return Err(format!("{key}: a value can be text, a number, yes/no, or a list of those")),
    })
}

/// The table holding `key`'s last part, created (as a `[section]`) if needed.
fn table_for<'a>(doc: &'a mut DocumentMut, key: &'a str) -> (&'a mut Table, &'a str) {
    let mut parts: Vec<&str> = key.split('.').collect();
    let last = parts.pop().expect("a key has a name");
    let mut t = doc.as_table_mut();
    for p in parts {
        if !t.get(p).is_some_and(Item::is_table) {
            t.insert(p, Item::Table(Table::new()));
        }
        t = t[p].as_table_mut().expect("just made a table");
    }
    (t, last)
}

fn put(doc: &mut DocumentMut, key: &str, mut value: Value) {
    let (t, name) = table_for(doc, key);
    match t.get_mut(name).and_then(Item::as_value_mut) {
        // Keep the comment and spacing around a value that's already there.
        Some(old) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        None => {
            t.insert(name, Item::Value(value));
        }
    }
}

fn remove(doc: &mut DocumentMut, key: &str) {
    let (mut parts, mut t) = (key.split('.').peekable(), doc.as_table_mut());
    while let Some(p) = parts.next() {
        if parts.peek().is_none() {
            t.remove(p);
            return;
        }
        match t.get_mut(p).and_then(Item::as_table_mut) {
            Some(sub) => t = sub,
            None => return,
        }
    }
}

fn pointer<'a>(v: &'a Json, key: &str) -> Option<&'a Json> {
    v.pointer(&format!("/{}", key.replace('.', "/")))
}

/// Keep a copy of `before`, then replace `file` with `after` atomically,
/// keeping its permissions. Returns the copy's path.
fn write(file: &Path, before: &str, after: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = file.file_name().and_then(|n| n.to_str()).ok_or("The config file has no name")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let backup = dir.join(format!("{name}.bak-{stamp}"));
    let perms = std::fs::metadata(file).map_err(|e| e.to_string())?.permissions();
    let fail = |what: &str, e: std::io::Error| format!("Couldn't {what} beside {}: {e}", file.display());
    std::fs::write(&backup, before).map_err(|e| fail("keep a backup", e))?;
    std::fs::set_permissions(&backup, perms.clone()).map_err(|e| fail("keep a backup", e))?;
    let tmp = dir.join(format!(".{name}.saving-{}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.set_permissions(perms)?;
        f.write_all(after.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, file)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail("save the new settings", e));
    }
    prune(dir, name);
    Ok(backup)
}

/// Keep only the newest backups.
fn prune(dir: &Path, name: &str) {
    let prefix = format!("{name}.bak-");
    let mut found: Vec<(u64, PathBuf)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_str()?.strip_prefix(&prefix)?.parse().ok()?;
        Some((n, e.path()))
    }).collect();
    found.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    for (_, p) in found.into_iter().skip(BACKUPS) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FILE: &str = "# My Trill\nname = \"Trill\"\n\n[library]\n# Where the music lives\nmusic_dirs = [\"/a\"] # main\nwatch = true\n";

    fn edit(edits: &[(&str, Json)], overridden: &[&str]) -> Result<String, String> {
        let edits: Vec<(String, Json)> = edits.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        edit_text(FILE, &edits, overridden)
    }

    #[test]
    fn keeps_comments_and_layout() {
        let out = edit(&[("library.music_dirs", json!(["/a", "/b"]))], &[]).unwrap();
        assert_eq!(out, FILE.replace("[\"/a\"]", "[\"/a\", \"/b\"]"));
    }

    #[test]
    fn adds_sections_and_removes_settings() {
        let out = edit(&[("radio.delay_secs", json!(5)), ("library.watch", Json::Null)], &[]).unwrap();
        assert!(out.contains("[radio]\ndelay_secs = 5"));
        assert!(!out.contains("watch"));
        assert!(out.contains("# Where the music lives"));
    }

    #[test]
    fn refuses_unknown_and_overridden() {
        assert!(edit(&[("library.musik_dirs", json!([]))], &[]).unwrap_err().contains("Unknown"));
        assert!(edit(&[("library.music_dirs", json!([]))], &["library.music_dirs"]).unwrap_err().contains("--music"));
        assert!(edit(&[("library.watch", json!({"a": 1}))], &[]).is_err());
    }

    #[test]
    fn saves_atomically_with_a_backup() {
        let dir = std::env::temp_dir().join(format!("trill-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("trill.toml");
        std::fs::write(&file, FILE).unwrap();
        // A wrong type is refused and nothing is written.
        assert!(set(&file, "library.watch", json!("often"), &[]).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FILE);
        let saved = set(&file, "library.watch", json!(false), &[]).unwrap();
        assert_eq!(saved.changed, vec!["library.watch"]);
        assert!(saved.restart);
        assert_eq!(std::fs::read_to_string(saved.backup.unwrap()).unwrap(), FILE);
        assert!(std::fs::read_to_string(&file).unwrap().contains("watch = false"));
        // Saving the same value again changes nothing.
        assert_eq!(set(&file, "library.watch", json!(false), &[]).unwrap().changed, Vec::<String>::new());
        assert!(!set(&file, "lyrics.explicit_words", json!(["heck"]), &[]).unwrap().restart);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
