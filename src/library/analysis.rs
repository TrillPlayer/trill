//! Optional analysis supplied by file tags or by a local, verified tag writer.
//! No audio model or external process is required by the scanner.
use super::{Kind, Library, TrackId, scan::RawTrack};
use lofty::tag::{ItemKey, Tag};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS medic_work(
 id INTEGER PRIMARY KEY,path TEXT NOT NULL,size INTEGER NOT NULL,ns INTEGER NOT NULL,
 status TEXT NOT NULL,patch TEXT,reason TEXT,retry INTEGER DEFAULT 0,attempts INTEGER DEFAULT 0,
 changed INTEGER DEFAULT 0,backup TEXT,stage_ns INTEGER,stage_size INTEGER);
CREATE INDEX IF NOT EXISTS medic_work_state ON medic_work(status,retry);
CREATE TABLE IF NOT EXISTS medic_layers(path TEXT PRIMARY KEY,size INTEGER,ns INTEGER,patch TEXT);
CREATE TABLE IF NOT EXISTS medic_catalogue(key TEXT PRIMARY KEY,result TEXT,expires INTEGER);
CREATE TABLE IF NOT EXISTS track_analysis(
 track_id INTEGER PRIMARY KEY, uuid TEXT, audio_hash TEXT, model TEXT, moods TEXT NOT NULL, bpm REAL,
 energy REAL, relaxed REAL, aggressive REAL, acoustic REAL, electronic REAL, danceable REAL,
 instrumental REAL, happy REAL, sad REAL, dynamics_db REAL, brightness REAL);
CREATE INDEX IF NOT EXISTS analysis_uuid ON track_analysis(uuid) WHERE uuid IS NOT NULL;
CREATE INDEX IF NOT EXISTS analysis_hash ON track_analysis(audio_hash) WHERE audio_hash IS NOT NULL;
";

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize, PartialEq)]
#[serde(default)]
pub struct Analysis {
    pub uuid: Option<String>,
    pub audio_hash: Option<String>,
    pub model: Option<String>,
    pub moods: Vec<String>,
    pub bpm: Option<f64>,
    pub energy: Option<f64>,
    relaxed: Option<f64>,
    aggressive: Option<f64>,
    acoustic: Option<f64>,
    electronic: Option<f64>,
    danceable: Option<f64>,
    instrumental: Option<f64>,
    happy: Option<f64>,
    sad: Option<f64>,
    dynamics_db: Option<f64>,
    brightness: Option<f64>,
}
fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && s != "00000000-0000-0000-0000-000000000000"
}
fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn unit(n: Option<f64>) -> Option<f64> {
    n.filter(|x| (0.0..=1.0).contains(x))
}
impl Analysis {
    pub(super) fn from_tag(t: &Tag) -> Self {
        let mut attrs = HashMap::new();
        let mut tempo = None;
        for item in t.items() {
            if let ItemKey::Unknown(k) = item.key()
                && let Some(v) = item.value().text()
            {
                let key = k.to_ascii_uppercase();
                let key = key.rsplit(':').next().unwrap_or_default();
                if key == "TEMPO" {
                    tempo = v.trim().parse().ok();
                }
                if let Some(key) = key.strip_prefix("TRILL_") {
                    attrs.insert(key.to_owned(), v.trim());
                }
            }
        }
        let number = |name: &str| attrs.get(name).and_then(|v| v.parse().ok());
        let text = |name: &str| attrs.get(name).map(|s| s.to_string());
        let bpm = [ItemKey::IntegerBpm, ItemKey::Bpm]
            .iter()
            .find_map(|key| t.get_string(key)?.parse().ok())
            .or(tempo);
        Self {
            uuid: text("ID")
                .filter(|s| valid_uuid(s))
                .map(|s| s.to_ascii_lowercase()),
            audio_hash: text("AUDIO_SHA256").filter(|s| valid_hash(s)),
            model: text("ANALYSIS"),
            moods: super::scan::split_multi(t.get_strings(&ItemKey::Mood)),
            bpm,
            energy: number("ENERGY"),
            relaxed: number("RELAXED"),
            aggressive: number("AGGRESSIVE"),
            acoustic: number("ACOUSTIC"),
            electronic: number("ELECTRONIC"),
            danceable: number("DANCEABLE"),
            instrumental: number("INSTRUMENTAL"),
            happy: number("HAPPY"),
            sad: number("SAD"),
            dynamics_db: number("DYNAMICS_DB"),
            brightness: number("BRIGHTNESS"),
        }
    }
    /// A track's analysis as the library has it.
    pub(super) fn load(tx: &Transaction<'_>, id: TrackId) -> rusqlite::Result<Self> {
        Ok(tx.prepare_cached("SELECT uuid,audio_hash,model,moods,bpm,energy,relaxed,aggressive,acoustic,electronic,danceable,instrumental,happy,sad,dynamics_db,brightness
         FROM track_analysis WHERE track_id=?")?.query_row([id], |r| Ok(Self {
            uuid: r.get(0)?, audio_hash: r.get(1)?, model: r.get(2)?,
            moods: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(), bpm: r.get(4)?,
            energy: r.get(5)?, relaxed: r.get(6)?, aggressive: r.get(7)?, acoustic: r.get(8)?, electronic: r.get(9)?,
            danceable: r.get(10)?, instrumental: r.get(11)?, happy: r.get(12)?, sad: r.get(13)?,
            dynamics_db: r.get(14)?, brightness: r.get(15)?,
        })).optional()?.unwrap_or_default())
    }
    pub(super) fn store(&self, tx: &Transaction<'_>, id: i64) -> rusqlite::Result<()> {
        if *self == Self::default() {
            tx.prepare_cached("DELETE FROM track_analysis WHERE track_id=?")?
                .execute([id])?;
            return Ok(());
        }
        tx.prepare_cached("INSERT OR REPLACE INTO track_analysis(track_id,uuid,audio_hash,model,moods,bpm,energy,relaxed,aggressive,acoustic,electronic,danceable,instrumental,happy,sad,dynamics_db,brightness)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?.execute(params![id,self.uuid,self.audio_hash,self.model,
            serde_json::json!(self.moods).to_string(),self.bpm.filter(|x|(1.0..=500.0).contains(x)),
            unit(self.energy),unit(self.relaxed),unit(self.aggressive),unit(self.acoustic),unit(self.electronic),
            unit(self.danceable),unit(self.instrumental),unit(self.happy),unit(self.sad),
            self.dynamics_db.filter(|x|x.is_finite()),unit(self.brightness)])?;
        Ok(())
    }
}

// Reuse an old numeric ID only for a unique move in the same scan. A copy
// with its original still present must never take over its plays or rating.
pub(super) fn relink(
    tx: &Transaction<'_>,
    raws: &mut [RawTrack],
    removed: &[TrackId],
) -> rusqlite::Result<()> {
    if removed.is_empty() {
        return Ok(());
    }
    let gone: HashSet<_> = removed.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for r in raws.iter() {
        if let Some(u) = &r.analysis.uuid
            && !seen.insert(u.clone())
        {
            duplicates.insert(u.clone());
        }
    }
    let mut st=tx.prepare("SELECT t.id,t.added,d.path||'/'||t.file,a.audio_hash FROM track_analysis a
        JOIN tracks t ON t.id=a.track_id JOIN dirs d ON d.id=t.dir_id WHERE a.uuid=? AND t.kind IN (0,2) LIMIT 2")?;
    for r in raws
        .iter_mut()
        .filter(|r| r.id.is_none() && r.kind != Some(Kind::Audiobook))
    {
        let Some(u) = &r.analysis.uuid else { continue };
        if duplicates.contains(u) {
            continue;
        }
        let mut rows = st.query([u])?;
        let Some(row) = rows.next()? else { continue };
        let id = row.get::<_, TrackId>(0)?;
        let added = row.get(1)?;
        let path = row.get::<_, String>(2)?;
        let hash = row.get::<_, Option<String>>(3)?;
        let mismatch = matches!((&hash, &r.analysis.audio_hash), (Some(a), Some(b)) if a != b);
        if !gone.contains(&id) || rows.next()?.is_some() || mismatch {
            continue;
        }
        r.id = Some(id);
        r.added = added;
        tx.execute(
            "UPDATE OR IGNORE stats SET path=? WHERE path=?",
            params![r.path.to_string_lossy(), path],
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Receipt {
    moods: Vec<String>,
    bpm: Option<String>,
    genres: Option<Vec<String>>,
}
struct Update {
    path: PathBuf,
    id: i64,
    old_size: i64,
    old_ns: i64,
    size: i64,
    ns: i64,
    data: Analysis,
    genres: Option<Vec<String>>,
}
fn stamp(path: &Path) -> Option<(i64, i64)> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    Some((
        m.len().try_into().ok()?,
        m.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos()
            .try_into()
            .ok()?,
    ))
}
fn updates(db: &Path, paths: &[PathBuf]) -> rusqlite::Result<Vec<Update>> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    c.busy_timeout(std::time::Duration::from_millis(300))?;
    let mut q = c.prepare(
        "SELECT r.source_id,r.old_size,r.old_ns,r.uuid,r.audio_hash,r.receipt,a.model,a.features
        FROM recordings r JOIN analysis a USING(uuid) WHERE r.path=? AND r.size=? AND r.mtime_ns=?
        AND r.status IN ('ready','written','done')",
    )?;
    let mut found = Vec::new();
    for p in paths {
        let Some((size, ns)) = stamp(p) else { continue };
        let mut rows = q.query(params![p.to_string_lossy(), size, ns])?;
        let Some(row) = rows.next()? else { continue };
        let uuid: String = row.get(3)?;
        let hash: Option<String> = row.get(4)?;
        if !valid_uuid(&uuid) || hash.as_deref().is_some_and(|h| !valid_hash(h)) {
            continue;
        }
        let Ok(mut data) = serde_json::from_str::<Analysis>(&row.get::<_, String>(7)?) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_str::<Receipt>(&row.get::<_, String>(5)?) else {
            continue;
        };
        data.uuid = Some(uuid);
        data.audio_hash = hash;
        data.model = Some(row.get(6)?);
        data.bpm = receipt.bpm.and_then(|s| s.parse().ok());
        data.moods = super::scan::split_multi(receipt.moods.iter().map(String::as_str));
        found.push(Update {
            path: p.clone(),
            id: row.get(0)?,
            old_size: row.get(1)?,
            old_ns: row.get(2)?,
            size,
            ns,
            data,
            genres: receipt.genres,
        });
    }
    Ok(found)
}

fn set_genres(tx: &Transaction<'_>, id: i64, genres: &[String]) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM track_genres WHERE track_id=?", [id])?;
    for g in genres.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let key = super::fold(g);
        let key = if key.is_empty() {
            g.to_lowercase()
        } else {
            key
        };
        tx.execute("INSERT INTO genres(name,fold,used) VALUES(?,?,1) ON CONFLICT(fold) DO UPDATE SET used=1", params![g, key])?;
        tx.execute(
            "INSERT OR IGNORE INTO track_genres SELECT ?,id FROM genres WHERE fold=?",
            params![id, key],
        )?;
    }
    Ok(())
}

// Audio features and genres don't change album membership, search text or
// credits. Avoid rebuilding those tables once for every song in a batch.
pub(crate) fn update_features(
    tx: &Transaction<'_>,
    id: u32,
    raw: &RawTrack,
    genres: bool,
) -> rusqlite::Result<()> {
    let changed = tx.execute(
        "UPDATE tracks SET size=?,mtime=? WHERE id=? AND kind IN (0,2)",
        params![raw.size as i64, raw.mtime, id],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    raw.analysis.store(tx, i64::from(id))?;
    if genres {
        set_genres(tx, i64::from(id), &raw.genres)?;
        tx.execute("DELETE FROM genres WHERE NOT EXISTS(SELECT 1 FROM track_genres WHERE genre_id=genres.id)",[])?;
    }
    Ok(())
}

/// A receipt is published before atomic replacement. Check the new file and
/// the old library row before taking the fast path. Anything else stays with
/// the ordinary watcher, including independent edits during a bulk import.
pub(crate) fn import(lib: &Library, paths: &mut Vec<PathBuf>) -> rusqlite::Result<usize> {
    let db = lib.db.path.with_file_name("analysis.db");
    if !db.is_file() {
        return Ok(0);
    }
    let batch = updates(&db, paths)?;
    if batch.is_empty() {
        return Ok(0);
    }
    let mut handled = HashSet::new();
    lib.db.write(|c| {
        let tx = c.transaction()?;
        let mut genres_changed = false;
        for u in batch {
            if stamp(&u.path) != Some((u.size, u.ns)) {
                continue;
            }
            let old = tx.query_row(
                "SELECT t.size,t.mtime FROM tracks t JOIN dirs d ON d.id=t.dir_id
                 WHERE t.id=? AND t.kind IN (0,2) AND d.path||'/'||t.file=?",
                params![u.id, u.path.to_string_lossy()],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            ).optional()?;
            if old != Some((u.old_size, u.old_ns / 1_000_000_000)) {
                continue;
            }
            tx.execute("UPDATE tracks SET size=?,mtime=? WHERE id=?", params![u.size, u.ns / 1_000_000_000, u.id])?;
            u.data.store(&tx, u.id)?;
            if let Some(genres) = u.genres {
                set_genres(&tx,u.id,&genres)?;
                genres_changed = true;
            }
            handled.insert(u.path);
        }
        if genres_changed {
            tx.execute("DELETE FROM genres WHERE NOT EXISTS(SELECT 1 FROM track_genres WHERE genre_id=genres.id)", [])?;
        }
        tx.commit()
    })?;
    paths.retain(|p| !handled.contains(p));
    if !handled.is_empty() {
        lib.bump_generation();
    }
    Ok(handled.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scan::{apply, read_file};
    const U: &str = "c89b46ba-2a79-4e25-bf98-9537da10da87";
    fn dir() -> PathBuf {
        let root = std::env::temp_dir().join(format!("trill-analysis-{}", fastrand::u64(..)));
        std::fs::create_dir(&root).unwrap();
        root
    }
    #[test]
    fn move_and_copy() {
        let root = dir();
        let l = Library::open(&root.join("trill.db")).unwrap();
        let roots = [(root.clone(), Kind::Music)];
        let song = RawTrack {
            path: root.join("1.mp3"),
            title: "Song".into(),
            analysis: Analysis {
                uuid: Some(U.into()),
                audio_hash: Some("a".repeat(64)),
                ..Default::default()
            },
            ..Default::default()
        };
        l.db.write(|c| apply(c, &roots, vec![song.clone()], &[]))
            .unwrap();
        let id = l.find_track_by_path(&song.path).unwrap();
        l.set_rating(&song.path, 80);
        let moved = RawTrack {
            path: root.join("2.mp3"),
            ..song.clone()
        };
        let another = RawTrack {
            path: root.join("3.mp3"),
            title: "Another".into(),
            ..Default::default()
        };
        l.db.write(|c| apply(c, &roots, vec![another, moved.clone()], &[id]))
            .unwrap();
        assert_eq!(l.find_track_by_path(&moved.path), Some(id));
        assert_eq!(l.stats_for(&moved.path), Some((0, 80)));
        l.db.write(|c| apply(c, &roots, vec![song.clone()], &[]))
            .unwrap();
        assert_ne!(l.find_track_by_path(&song.path), Some(id));
        assert_eq!(l.stats_for(&song.path), None);
        drop(l);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn only_matching_receipts_skip_scans() {
        check_receipt(Some("b".repeat(64)));
        check_receipt(None);
    }

    fn check_receipt(hash: Option<String>) {
        let root = dir();
        let l = Library::open(&root.join("trill.db")).unwrap();
        let path = root.join("test.mp3");
        let other = root.join("other.mp3");
        let song = RawTrack {
            path: path.clone(),
            title: "Song".into(),
            size: 7,
            mtime: 10,
            genres: vec!["Trance".into()],
            ..Default::default()
        };
        l.db.write(|c| apply(c, &[(root.clone(), Kind::Music)], vec![song], &[]))
            .unwrap();
        let id = l.find_track_by_path(&path).unwrap();
        let mut paths = vec![path.clone(), other.clone()];
        assert_eq!(import(&l, &mut paths).unwrap(), 0);
        std::fs::write(&path, b"modified").unwrap();
        let (size, ns) = stamp(&path).unwrap();
        let db = Connection::open(root.join("analysis.db")).unwrap();
        db.execute_batch("CREATE TABLE recordings(source_id,old_size,old_ns,uuid,audio_hash,receipt,path,size,mtime_ns,status);
        CREATE TABLE analysis(uuid,model,features);").unwrap();
        db.execute(
            "INSERT INTO recordings VALUES(?,7,10000000000,?,?,?,?,?,?,'ready')",
            params![
                id,
                U,
                hash,
                r#"{"moods":["Relaxed"],"genres":["Jazz"]}"#,
                path.to_str(),
                size,
                ns - 1
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO analysis VALUES(?,'test',?)",
            params![U, r#"{"energy":0.2,"danceable":1.2}"#],
        )
        .unwrap();
        assert_eq!(import(&l, &mut paths).unwrap(), 0);
        db.execute("UPDATE recordings SET mtime_ns=?, audio_hash='bad'", [ns])
            .unwrap();
        assert_eq!(import(&l, &mut paths).unwrap(), 0);
        db.execute("UPDATE recordings SET audio_hash=?", [hash])
            .unwrap();
        assert_eq!(import(&l, &mut paths).unwrap(), 1);
        assert_eq!(paths, vec![other]);
        assert!(l.db.read(|c|c.prepare("SELECT 1 FROM track_analysis a JOIN tracks t ON t.id=a.track_id JOIN track_genres tg ON tg.track_id=t.id JOIN genres g ON g.id=tg.genre_id WHERE a.uuid=? AND a.energy=0.2 AND a.danceable IS NULL AND t.size=8 AND g.name='Jazz'")?.exists([U])).unwrap());
        drop(db);
        drop(l);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[ignore = "set TRILL_ANALYSIS_FIXTURES to locally tagged test copies"]
    fn real_formats() {
        let root = std::env::var("TRILL_ANALYSIS_FIXTURES").unwrap();
        let mut failures = vec![];
        for entry in std::fs::read_dir(root).unwrap() {
            let p = entry.unwrap().path();
            let r = read_file(&p, p.metadata().unwrap().len(), 0);
            eprintln!("{} {:?} {:?}", p.display(), r.genres, r.analysis);
            if r.analysis.uuid.is_none() || r.analysis.energy.is_none() {
                failures.push(p)
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }
}
