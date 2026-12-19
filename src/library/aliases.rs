//! Other names for an artist ("Belle and Sebastian" for our "Belle &
//! Sebastian"), so names from outside services find the library's artist:
//! similar and related artists, top tracks, tours. They are also sent to data
//! providers with the artist's name, so a service with two artists of that
//! name ("Korn" and the band "KoЯn") can pick the right one.
//!
//! Aliases live in the `artist_aliases` table, keyed by the artist's folded
//! name (it survives a rescan that renumbers artists), and in the artist's
//! `artist.nfo` as `<alias>` elements, so they survive a rebuilt database.
//! They are read back from the NFOs when Trill starts.
//!
//! A name is matched to an artist exactly, then by an alias, then loosely:
//! "&" and "and" are the same, as are a leading "The" and spacing ("Smash
//! Mouth", "Smashmouth"). A loose match an outside service makes is saved as
//! an alias, noting the service, so it can be seen (and removed) later.

use super::{Library, fold, nfo};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq)]
pub struct Alias {
    pub name: String,
    /// Where it came from: "" when set by hand, else the service ("Deezer").
    #[serde(default)]
    pub source: String,
}

/// The key an artist is stored under (`artists.fold`): the folded name, or the
/// lowercased name when folding leaves nothing ("@", "!!!").
pub fn artist_key(name: &str) -> String {
    let f = fold(name);
    if f.is_empty() { name.trim().to_lowercase() } else { f }
}

/// The loose form of a name: folded, without "and" or a leading "The",
/// without spaces. "" when nothing is left to match on ("!!!").
pub fn match_key(name: &str) -> String {
    let f = fold(name);
    let mut words: Vec<&str> = f.split(' ').filter(|w| !w.is_empty() && *w != "and").collect();
    // "The The" stays "thethe": the article goes only when a real name is left.
    if words.len() > 1 && words[0] == "the" && words[1..].concat().len() >= 4 {
        words.remove(0);
    }
    words.concat()
}

/// Bumped whenever aliases change, so lookups cached elsewhere are redone.
static VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn version() -> u64 {
    VERSION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Loose keys of the library's performers; keys two artists share are left out.
struct Index {
    generation: u64,
    keys: HashMap<String, u32>,
}

static INDEX: Mutex<Option<Arc<Index>>> = Mutex::new(None);

fn index(lib: &Library) -> Option<Arc<Index>> {
    let generation = lib.generation();
    if let Some(i) = INDEX.lock().as_ref().filter(|i| i.generation == generation) {
        return Some(i.clone());
    }
    let rows: Vec<(u32, String)> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT id, name FROM artists WHERE (roles & 1) != 0")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }).ok()?;
    let mut keys: HashMap<String, u32> = HashMap::new();
    for (id, name) in rows {
        let k = match_key(&name);
        if k.is_empty() {
            continue;
        }
        keys.entry(k).and_modify(|v| *v = u32::MAX).or_insert(id);
    }
    keys.retain(|_, v| *v != u32::MAX);
    let i = Arc::new(Index { generation, keys });
    *INDEX.lock() = Some(i.clone());
    Some(i)
}

/// The library artist (a performer) a name from elsewhere means. `source`
/// names the service it came from: a loose match is then saved as an alias.
pub fn artist_named(lib: &Library, name: &str, source: Option<&str>) -> Option<u32> {
    let f = artist_key(name);
    if f.is_empty() {
        return None;
    }
    let exact: Option<u32> = lib.db.read(|c| c.query_row("SELECT id FROM artists WHERE fold = ?1 AND (roles & 1) != 0", [&f], |r| r.get(0)).optional()).ok().flatten();
    if exact.is_some() {
        return exact;
    }
    let key = match_key(name);
    if key.is_empty() {
        return None;
    }
    let aliased: Option<u32> = lib.db.read(|c| c.query_row(
        "SELECT a.id FROM artist_aliases x JOIN artists a ON a.fold = x.artist_fold WHERE x.key = ?1 AND (a.roles & 1) != 0 LIMIT 1",
        [&key], |r| r.get(0)).optional()).ok().flatten();
    if aliased.is_some() {
        return aliased;
    }
    let id = *index(lib)?.keys.get(&key)?;
    if let Some(source) = source {
        add(lib, id, name, source);
    }
    Some(id)
}

/// An artist's aliases.
pub fn aliases(lib: &Library, artist_id: u32) -> Vec<Alias> {
    lib.db.read(|c| {
        let mut st = c.prepare(
            "SELECT x.alias, x.source FROM artist_aliases x JOIN artists a ON a.fold = x.artist_fold WHERE a.id = ?1 ORDER BY x.alias COLLATE NOCASE",
        )?;
        st.query_map([artist_id], |r| Ok(Alias { name: r.get(0)?, source: r.get(1)? }))?.collect()
    }).unwrap_or_default()
}

/// Add one alias (not the artist's own name, nor one it has).
pub fn add(lib: &Library, artist_id: u32, alias: &str, source: &str) {
    let mut all = aliases(lib, artist_id);
    let f = fold(alias);
    if match_key(alias).is_empty() || all.iter().any(|a| fold(&a.name) == f) {
        return;
    }
    tracing::info!("artist {artist_id}: also known as {alias:?}{}", if source.is_empty() { String::new() } else { format!(" (from {source})") });
    all.push(Alias { name: alias.trim().to_string(), source: source.to_string() });
    if let Err(e) = set(lib, artist_id, all) {
        tracing::warn!("couldn't save artist {artist_id}'s aliases: {e}");
    }
}

/// Replace an artist's aliases, in the database and the artist's NFO.
pub fn set(lib: &Library, artist_id: u32, list: Vec<Alias>) -> Result<Vec<Alias>, String> {
    let (name, artist_fold): (String, String) = lib.db.read(|c| c.query_row("SELECT name, fold FROM artists WHERE id = ?1", [artist_id], |r| Ok((r.get(0)?, r.get(1)?))))
        .map_err(|_| "no such artist".to_string())?;
    // Spelled differently from their own name and from each other (a loose
    // match is spelled differently, though its loose key is the same).
    let mut seen = std::collections::HashSet::from([artist_fold.clone()]);
    let list: Vec<Alias> = list.into_iter()
        .map(|a| Alias { name: a.name.trim().to_string(), source: a.source })
        .filter(|a| !match_key(&a.name).is_empty() && seen.insert(fold(&a.name)))
        .collect();
    lib.db.write(|c| {
        let tx = c.transaction()?;
        tx.execute("DELETE FROM artist_aliases WHERE artist_fold = ?1", [&artist_fold])?;
        for a in &list {
            tx.execute("INSERT OR REPLACE INTO artist_aliases(artist_fold, alias, key, source) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![artist_fold, a.name, match_key(&a.name), a.source])?;
        }
        tx.commit()
    }).map_err(|e| e.to_string())?;
    VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    save_nfo(lib, artist_id, &name, &list);
    Ok(list)
}

/// Write the aliases into the artist's NFO (when the artist has a folder of
/// their own and the NFO there is Trill's or there is none).
fn save_nfo(lib: &Library, artist_id: u32, name: &str, list: &[Alias]) {
    let Some(dir) = crate::toplists::artist_dir(lib, artist_id) else { return };
    let path = dir.join(nfo::ARTIST);
    let Some(mut doc) = nfo::editable(&path, "artist") else { return };
    let names: Vec<String> = list.iter().map(|a| a.name.clone()).collect();
    let same = doc.get_all("alias") == names.iter().map(String::as_str).collect::<Vec<_>>();
    if same && (path.exists() || names.is_empty()) {
        return;
    }
    if doc.get("name").is_none() {
        doc.set("name", name);
    }
    // After the name, where a reader looks for it.
    if doc.fields.iter().all(|(k, _)| k != "alias") {
        let at = doc.fields.iter().position(|(k, _)| k == "name").map(|i| i + 1).unwrap_or(0);
        doc.fields.insert(at, ("alias".into(), String::new()));
    }
    doc.set_all("alias", &names);
    doc.sources.retain(|s| !s.field.starts_with("alias:"));
    for a in list.iter().filter(|a| !a.source.is_empty()) {
        doc.set_source(nfo::Source { field: format!("alias:{}", a.name), from: a.source.clone(), url: String::new(), fetched: nfo::now() });
    }
    match doc.write(&path) {
        Ok(true) => tracing::info!("wrote {}", path.display()),
        Ok(false) => {}
        Err(error) => tracing::warn!("couldn't write {}: {error}", path.display()),
    }
}

/// Read aliases from every artist's NFO into the database (they may have
/// been added by hand, or the database rebuilt). NFO aliases are added to
/// those in the database, never removing any.
pub fn load_from_nfos(lib: &Library) {
    let ids: Vec<u32> = lib.db.read(|c| {
        let mut st = c.prepare("SELECT DISTINCT artist_id FROM albums WHERE kind = 0")?;
        st.query_map([], |r| r.get(0))?.collect()
    }).unwrap_or_default();
    let mut found = 0;
    for id in ids {
        let Some(dir) = crate::toplists::artist_dir(lib, id) else { continue };
        let Some(doc) = nfo::Nfo::read(&dir.join(nfo::ARTIST)) else { continue };
        let names = doc.get_all("alias");
        if names.is_empty() {
            continue;
        }
        let Ok(artist_fold) = lib.db.read(|c| c.query_row("SELECT fold FROM artists WHERE id = ?1", [id], |r| r.get::<_, String>(0))) else { continue };
        let _ = lib.db.write(|c| {
            for n in &names {
                let from = doc.source(&format!("alias:{n}")).map(|s| s.from.clone()).unwrap_or_default();
                found += c.execute("INSERT OR IGNORE INTO artist_aliases(artist_fold, alias, key, source) VALUES(?1, ?2, ?3, ?4)",
                    rusqlite::params![artist_fold, n, match_key(n), from])?;
            }
            Ok(())
        });
    }
    if found > 0 {
        VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::info!("read {found} artist aliases from artist.nfo files");
    }
}

#[cfg(test)]
mod tests {
    use super::{artist_key, artist_named, match_key};

    #[test]
    fn loose_names() {
        assert_eq!(match_key("Belle & Sebastian"), match_key("Belle and Sebastian"));
        assert_eq!(match_key("Huey Lewis & The News"), match_key("Huey Lewis and the News"));
        assert_eq!(match_key("The Flying Pickets"), match_key("Flying Pickets"));
        assert_eq!(match_key("Smash Mouth"), match_key("Smashmouth"));
        assert_eq!(match_key("CeeLo Green"), match_key("Cee Lo Green"));
        assert_ne!(match_key("The The"), match_key("The"));
        assert_eq!(match_key("!!!"), "");
    }

    #[test]
    fn symbol_only_names() {
        assert_eq!(artist_key(" @ "), "@");
        assert_eq!(artist_key("The Band"), "the band");
        let root = std::env::temp_dir().join(format!("trill-aliases-{:016x}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let lib = super::Library::open(&root.join("test.db")).unwrap();
        lib.db.write(|c| c.execute("INSERT INTO artists(id,name,sort,fold,roles) VALUES(4,'@','@','@',1)", [])).unwrap();
        assert_eq!(artist_named(&lib, "@", None), Some(4));
        assert_eq!(artist_named(&lib, "   ", None), None);
        drop(lib);
        std::fs::remove_dir_all(root).unwrap();
    }
}
