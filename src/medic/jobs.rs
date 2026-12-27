//! Persistent per-track jobs, independent of the transient admin window.
use super::{
    Server,
    enrich::{self, Patch},
    models, provider, writer,
};
use crate::library::scan::{self, RawTrack};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[derive(Clone, Deserialize, Serialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub repair: bool,
    pub genres: bool,
    pub analysis: bool,
    pub mtg: bool,
    pub fingerprints: bool,
    pub musicbrainz: bool,
    pub mb_genres: bool,
    pub incoming: bool,
    /// Which library checks run (with each scan and in the background).
    pub checks: Checks,
    /// The single switch that came before `checks`: off turns them all off.
    #[serde(skip_serializing)]
    pub library: Option<bool>,
    pub backup: bool,
    pub verify: String,
    pub writers: usize,
    pub mib_s: u32,
    pub files_min: u32,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            repair: true,
            genres: false,
            analysis: false,
            mtg: false,
            fingerprints: false,
            musicbrainz: false,
            mb_genres: false,
            incoming: false,
            checks: Checks::default(),
            library: None,
            backup: true,
            verify: "tags".into(),
            writers: 2,
            mib_s: 20,
            files_min: 0,
        }
    }
}
/// One switch per library check, named after the finding it produces.
/// All on unless turned off in Medic's options.
#[derive(Clone, Deserialize, Serialize, Debug, PartialEq)]
#[serde(default)]
pub struct Checks {
    pub misplaced_book: bool,
    pub damaged_tags: bool,
    pub missing_covers: bool,
    pub missing_genres: bool,
    pub unknown_release: bool,
    pub copies: bool,
    pub unnumbered_discs: bool,
    pub track_numbers: bool,
    pub books_without_year: bool,
    pub bins: bool,
    pub empty_folders: bool,
    pub orphan_lyrics: bool,
    pub disk: bool,
    pub imports: bool,
}
impl Default for Checks {
    fn default() -> Self {
        Self::all(true)
    }
}
impl Checks {
    fn all(on: bool) -> Self {
        Self {
            misplaced_book: on,
            damaged_tags: on,
            missing_covers: on,
            missing_genres: on,
            unknown_release: on,
            copies: on,
            unnumbered_discs: on,
            track_numbers: on,
            books_without_year: on,
            bins: on,
            empty_folders: on,
            orphan_lyrics: on,
            disk: on,
            imports: on,
        }
    }
}
pub fn policy(s: &Server) -> Policy {
    let mut p: Policy = s
        .lib
        .db
        .get_setting("medic.policy")
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    if p.library.take() == Some(false) {
        p.checks = Checks::all(false);
    }
    p
}
pub fn configure(s: &Server, p: &Policy) -> Result<()> {
    if !(1..=16).contains(&p.writers)
        || p.mib_s > 4096
        || p.files_min > 60000
        || !matches!(p.verify.as_str(), "tags" | "audio" | "none")
    {
        return Err("Invalid safety or speed settings".into());
    }
    if p.analysis && !p.mtg {
        return Err("Audio analysis requires agreement to the MTG model terms".into());
    }
    if p.mb_genres && !p.musicbrainz {
        return Err("Enable MusicBrainz lookups to use its genre data".into());
    }
    s.lib
        .db
        .set_setting("medic.policy", Some(&serde_json::to_string(p)?));
    Ok(())
}
/// Direct copies into an established music library bypass inbox staging.
/// Record the exact revision with the new track in the same transaction.
pub(crate) fn queue_import(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    r: &RawTrack,
) -> rusqlite::Result<()> {
    if r.duration_ms == 0 || r.path.parent().is_some_and(crate::intake::published) {
        return Ok(());
    }
    let Ok((size, ns)) = writer::stamp(&r.path) else {
        return Ok(());
    };
    if size != r.size || ns / 1_000_000_000 != r.mtime {
        return Ok(());
    }
    tx.prepare_cached(&format!(
        "INSERT OR IGNORE INTO medic_work(id,path,size,ns,status,patch)
        SELECT t.id,?,t.size,?,'pending',? FROM tracks t WHERE t.id=? AND t.kind=0 AND NOT {}",
        crate::library::dj::LIKELY_BOOK
    ))?
    .execute(params![
        r.path.to_string_lossy(),
        ns,
        r#"{"auto_import":true}"#,
        id
    ])?;
    Ok(())
}
pub(crate) fn wake() {
    WAKE.notify_one();
}

pub fn overlay(tx: &rusqlite::Transaction<'_>, raws: &mut [RawTrack]) -> rusqlite::Result<()> {
    if !tx
        .prepare("SELECT 1 FROM medic_layers LIMIT 1")?
        .exists([])?
    {
        return Ok(());
    }
    let mut q = tx.prepare_cached("SELECT ns,patch FROM medic_layers WHERE path=? AND size=?")?;
    for r in raws.iter_mut().filter(|r| r.stored.is_none()) {
        if let Some((ns, txt)) = q
            .query_row(params![r.path.to_string_lossy(), r.size as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .optional()?
            && writer::stamp(&r.path).ok() == Some((r.size, ns))
            && let Ok(p) = serde_json::from_str::<Patch>(&txt)
        {
            p.apply(r);
        }
    }
    Ok(())
}
static BUSY: AtomicBool = AtomicBool::new(false);
static INSTALL: AtomicBool = AtomicBool::new(false);
static CONTROL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(crate) fn paused(s: &Server) -> bool {
    s.lib.db.get_setting("medic.pause").as_deref() == Some("1")
}
pub fn badge(s: &Server) -> usize {
    let intake = s.intake.status(s.cfg.library.intake);
    let imports = intake["entries"].as_array().map_or(0, Vec::len)
        + intake["inboxes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| x["error"].is_string())
            .count();
    let existing = super::report().0.map_or(0, |r| {
        r.findings
            .iter()
            .filter(|f| f.severity != "info" && f.id != "imports")
            .map(|f| f.total)
            .sum::<usize>()
    });
    let open=s.lib.db.read(|c|c.query_row("SELECT COUNT(*) FROM medic_work WHERE status NOT IN ('done','accepted','unchanged','kept')",[],|r|r.get::<_,u32>(0))).unwrap_or_default();
    imports + existing + open as usize + crate::library::tagqueue::failures(&s.lib).len()
}
/// Forget jobs for songs that left the library or whose file is gone.
/// Jobs mid-write, and done jobs that still hold an undo backup, stay.
/// Blocking (it looks at the disk).
pub fn sweep(s: &Server) -> Result<usize> {
    let rows: Vec<(u32, String)> = s.lib.db.read(|c| {
        let mut q = c.prepare("SELECT id,path FROM medic_work WHERE backup IS NULL AND status NOT IN ('write','publishing','accept','undo','remove')")?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    let stale: Vec<u32> = rows
        .into_iter()
        .filter(|(_, p)| !Path::new(p).exists())
        .map(|(id, _)| id)
        .collect();
    let n = s.lib.db.write(|c| {
        let tx = c.transaction()?;
        let mut n = tx.execute("DELETE FROM medic_work WHERE backup IS NULL AND status NOT IN ('write','publishing','accept','undo','remove') AND id NOT IN (SELECT id FROM tracks)", [])?;
        for id in &stale {
            n += tx.execute("DELETE FROM medic_work WHERE id=? AND backup IS NULL", [id])?;
        }
        tx.commit()?;
        Ok(n)
    })?;
    if n > 0 {
        tracing::info!("medic: forgot {n} job(s) for songs no longer in the library");
    }
    Ok(n)
}
pub fn status(s: &Server, offset: usize) -> Result<Value> {
    // The listed jobs only: cheap enough for every refresh.
    let gone: Vec<u32> = s.lib.db.read(|c| {
        let mut q = c.prepare("SELECT id,path FROM medic_work WHERE backup IS NULL AND status IN ('review','ready','deferred','failed','accepted')")?;
        q.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
    })?.into_iter().filter(|(_, p)| !Path::new(p).exists()).map(|(id, _)| id).collect();
    if !gone.is_empty() {
        s.lib.db.write(|c| {
            for id in &gone {
                c.execute("DELETE FROM medic_work WHERE id=? AND backup IS NULL", [id])?;
            }
            Ok(())
        })?;
    }
    let (counts,rows,retry,rate,bytes,planned)=s.lib.db.read(|c|{
        let mut totals=json!({});
        let mut q=c.prepare("SELECT status,count(*) FROM medic_work GROUP BY status")?;
        let mut rs=q.query([])?;
        while let Some(r)=rs.next()?{totals[r.get::<_,String>(0)?]=json!(r.get::<_,u32>(1)?);}
        let mut list=c.prepare("SELECT id,path,status,patch,reason,backup IS NOT NULL,ns FROM medic_work WHERE status IN ('review','ready','deferred','failed','accepted') OR (status='done' AND backup IS NOT NULL) ORDER BY CASE status WHEN 'review' THEN 0 WHEN 'failed' THEN 1 WHEN 'ready' THEN 2 WHEN 'deferred' THEN 3 ELSE 4 END,id LIMIT 51 OFFSET ?")?;
        let rows=list.query_map([offset as i64],|r|Ok(json!({"id":r.get::<_,u32>(0)?,"path":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?,"patch":r.get::<_,Option<String>>(3)?.and_then(|x|serde_json::from_str::<Value>(&x).ok()),"reason":r.get::<_,Option<String>>(4)?,"backup":r.get::<_,bool>(5)?,"revision":r.get::<_,i64>(6)?.to_string()})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let retry=c.query_row("SELECT min(retry) FROM medic_work WHERE status='deferred'",[],|r|r.get::<_,Option<i64>>(0))?;
        let (rate,bytes,planned)=c.query_row("SELECT
          count(*) FILTER(WHERE changed>unixepoch()-60),
          coalesce(sum(size) FILTER(WHERE status='done' AND changed>unixepoch()-60 AND stage_size IS NOT NULL),0),
          coalesce(sum(size) FILTER(WHERE status IN ('ready','accepted','write')),0)
          FROM medic_work",[],|r|Ok((r.get::<_,u32>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
        Ok((totals,rows,retry,rate,bytes,planned))
    })?;
    Ok(
        json!({"rss_kib":crate::http::rss_kib(),"written_bytes_min":bytes,"planned_bytes":planned,
            "policy":policy(s),"paused":paused(s),"running":BUSY.load(Ordering::Relaxed),"installing":INSTALL.load(Ordering::Relaxed),"models":models::installed(s),"runtime":models::runtime().is_some(),"counts":counts,"rows":rows,"retry":retry,"rate":rate,"error":s.lib.db.get_setting("medic.error"),"badge":badge(s)}),
    )
}
pub async fn command(s: &Arc<Server>, v: Value) -> Result<Value> {
    let _lock = CONTROL.lock().await;
    let op = v["action"].as_str().ok_or("Missing action")?;
    let selector = |k: &str| -> Result<Option<u32>> {
        if v[k].is_null() {
            return Ok(None);
        }
        let n = v[k].as_u64().ok_or("Invalid track or album")?;
        Ok(Some(n.try_into()?))
    };
    let id = selector("id")?;
    if op == "status" {
        return status(s, v["offset"].as_u64().unwrap_or(0) as usize);
    }
    if op == "save" {
        let p: Policy = serde_json::from_value(v["policy"].clone())?;
        let old = policy(s);
        if (old.backup != p.backup || old.verify != p.verify)
            && s.lib.db.read(|c| {
                c.prepare(
                    "SELECT 1 FROM medic_work WHERE status IN ('write','publishing') LIMIT 1",
                )?
                .exists([])
            })?
        {
            return Err(
                "Wait for queued file changes to finish before changing write safety".into(),
            );
        }
        let checks_changed = old.checks != p.checks;
        configure(s, &p)?;
        if checks_changed {
            super::recheck(s.clone());
        }
    } else if op == "models" {
        if !policy(s).mtg {
            return Err("Accept the MTG terms before downloading".into());
        }
        install(s.clone());
    } else if op == "pause" {
        s.lib.db.set_setting("medic.pause", Some("1"));
    } else if op == "abandon" {
        // Drop the songs not yet looked at. Anything already found (reviews,
        // ready changes, failures) stays, and approved writes carry on. A song
        // being analysed right now finishes and is then discarded.
        let n = s.lib.db.write(|c| {
            c.execute(
                "DELETE FROM medic_work WHERE status IN ('pending','deferred') AND backup IS NULL",
                [],
            )
        })?;
        s.lib.db.set_setting("medic.error", None);
        WAKE.notify_one();
        return Ok(json!({"ok":true,"abandoned":n}));
    } else if op == "resume" {
        s.lib.db.set_setting("medic.pause", None);
        s.lib.db.set_setting("medic.error", None);
    } else if op == "scan" {
        let opt = policy(s);
        if opt.analysis && (!models::installed(s) || models::runtime().is_none()) {
            return Err("Install the model pack and ONNX Runtime first".into());
        }
        let album = selector("album")?;
        let srv = s.clone();
        tokio::task::spawn_blocking(move || sweep(&srv)).await??;
        super::recheck(s.clone());
        if opt.checks.missing_covers {
            if album.is_none() && id.is_none() {
                crate::artfetch::start(s.lib.clone(), s.cfg.artwork_cache(), false);
            }
        }
        s.lib.db.write(|c|c.execute(&format!("INSERT INTO medic_work(id,path,size,ns,status)
          SELECT t.id,d.path||'/'||t.file,t.size,t.mtime*1000000000,'pending' FROM tracks t JOIN dirs d ON d.id=t.dir_id
          WHERE t.kind=0 AND NOT {} AND (?1 IS NULL OR t.id=?1) AND (?2 IS NULL OR t.album_id=?2)
          ON CONFLICT(id) DO UPDATE SET status='pending',path=excluded.path,size=excluded.size,ns=excluded.ns,attempts=0,patch=NULL,reason=NULL,retry=0,changed=0,stage_ns=NULL,stage_size=NULL
          WHERE medic_work.status IN ('unchanged','failed','done','kept') AND medic_work.backup IS NULL
          AND (medic_work.status!='kept' OR medic_work.path!=excluded.path OR medic_work.size!=excluded.size OR medic_work.ns/1000000000!=excluded.ns/1000000000)",crate::library::dj::LIKELY_BOOK),params![id,album]))?;
    } else {
        let (target, from) = match op {
            "retry" => ("pending", "'deferred','failed'"),
            "write" => ("write", "'ready','accepted'"),
            "accept" => ("accept", "'ready'"),
            "remove" => ("remove", "'accepted'"),
            "keep" => ("kept", "'review','ready','failed','deferred'"),
            "undo" if id.is_some() => ("undo", "'done'"),
            "approve" if id.is_some() => ("ready", "'review'"),
            _ => return Err("Unknown Medic command".into()),
        };
        let rev = v["revision"].as_str().map(str::parse::<i64>).transpose()?;
        if id.is_some() && rev.is_none() {
            return Err("Refresh this proposal first".into());
        }
        if op == "write" && v["confirm"] != true {
            return Err("Confirm the file writes".into());
        }
        if op == "approve" {
            let use_genre = v["genre"] == true;
            let mut patch = s.lib.db.read(|c| {
                c.query_row(
                    "SELECT patch FROM medic_work WHERE id=? AND ns=? AND status='review'",
                    params![id, rev],
                    |r| r.get::<_, String>(0),
                )
            })?;
            let mut p: Patch = serde_json::from_str(&patch)?;
            if use_genre {
                if !policy(s).genres {
                    return Err("Enable genre suggestions first".into());
                }
                p.genre = Some(p.suggestion.take().ok_or("No suggested genre")?);
            }
            p.suggestion = None;
            p.review = false;
            if p.empty() {
                return Err("Nothing to apply".into());
            }
            patch = serde_json::to_string(&p)?;
            let n=s.lib.db.write(|c|c.execute("UPDATE medic_work SET status='ready',patch=? WHERE id=? AND ns=? AND status='review'",params![patch,id,rev]))?;
            if n == 0 {
                return Err("This proposal is out of date".into());
            }
            return Ok(json!({"ok":true}));
        }
        let extra = if op == "undo" {
            " AND backup IS NOT NULL"
        } else {
            ""
        };
        let count = v["count"].as_u64();
        if op == "write" && v["backup"].as_bool().is_some_and(|b| b != policy(s).backup) {
            return Err("The backup setting changed. Refresh Medic.".into());
        }
        let n=s.lib.db.write(|c|{
            let tx=c.transaction()?;
            let n=tx.execute(&format!("UPDATE medic_work SET status=?1,retry=0,reason=NULL,attempts=0,changed=0
                WHERE (?2 IS NULL OR id=?2) AND (?3 IS NULL OR ns=?3) AND status IN ({from}){extra}"),params![target,id,rev])?;
            if count.is_some_and(|x|x!=n as u64){return Ok(0)}
            tx.commit()?;
            Ok(n)
        })?;
        if n == 0 {
            return Err("No eligible changes. Refresh Medic.".into());
        }
    }
    WAKE.notify_one();
    Ok(json!({"ok":true}))
}
pub fn install(s: Arc<Server>) {
    if INSTALL.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let result = models::download(&s).await;
        s.lib.db.set_setting("medic.download", None);
        s.lib.db.set_setting(
            "medic.error",
            result.err().map(|e| e.to_string()).as_deref(),
        );
        INSTALL.store(false, Ordering::SeqCst);
    });
}
struct Task {
    id: u32,
    path: PathBuf,
    size: u64,
    ns: i64,
    action: String,
    attempts: u32,
    patch: Patch,
}
fn batch(s: &Server, n: usize) -> Result<Vec<Task>> {
    Ok(s.lib.db.read(|c|{
        let mut q=c.prepare("SELECT id,path,size,ns,status,attempts,patch FROM medic_work WHERE status IN ('publishing','write','accept','undo','remove','pending','deferred') AND retry<=unixepoch() ORDER BY CASE status WHEN 'publishing' THEN 0 WHEN 'pending' THEN 2 WHEN 'deferred' THEN 3 ELSE 1 END,id LIMIT ?")?;
        q.query_map([n as i64],|r|Ok(Task{id:r.get(0)?,path:PathBuf::from(r.get::<_,String>(1)?),size:r.get::<_,i64>(2)? as u64,ns:r.get(3)?,action:r.get(4)?,attempts:r.get(5)?,patch:r.get::<_,Option<String>>(6)?.and_then(|v|serde_json::from_str(&v).ok()).unwrap_or_default()}))?.collect()
    })?)
}
/// Checkpoint each inbox file against the exact drop revision and permissions.
/// A slow catalogue never holds a database lock or a publication lock.
pub async fn incoming(
    s: &Server,
    path: &Path,
    revision: &str,
    artist: &str,
    album: &str,
) -> Result<(Patch, Option<i64>)> {
    let policy = policy(s);
    if !policy.incoming {
        return Ok((Patch::default(), None));
    }
    let canonical = path.canonicalize()?;
    if !s
        .cfg
        .library
        .music_dirs
        .iter()
        .any(|root| canonical.starts_with(crate::intake::inbox_of(root)))
    {
        return Err("Track moved outside the music inbox".into());
    }
    let (size, ns) = writer::stamp(path)?;
    let key = format!("inbox-auto:{revision}:{path:?}:{size}:{ns}:{policy:?}");
    let previous = s
        .lib
        .db
        .read(|c| {
            c.query_row(
                "SELECT result FROM medic_catalogue WHERE key=? AND expires>unixepoch()",
                [&key],
                |r| r.get::<_, String>(0),
            )
            .optional()
        })?
        .and_then(|v| serde_json::from_str::<(Patch, Option<i64>, u32)>(&v).ok());
    let mut seed = Patch::default();
    let mut attempts = 0;
    if let Some((p, retry, n)) = previous {
        if retry.is_none_or(|t| t > provider::now()) {
            return Ok((p, retry));
        }
        seed.analysis = p.analysis;
        attempts = n;
    }
    let mut raw = scan::read_file(path, size, ns / 1_000_000_000);
    if raw.album.is_empty() {
        raw.album = album.into()
    }
    if raw.album_artists.is_empty() && !artist.is_empty() {
        raw.album_artists.push(artist.to_owned())
    }
    let (mut patch, mut retry) = enrich::plan(s, &raw, &policy, None, seed).await;
    patch.for_import(&policy);
    if retry.is_some() && (attempts >= 4 || sufficient(&raw, &patch, &policy)) {
        retry = None;
        patch
            .evidence
            .push("Catalogue unavailable. Used local results.".into());
    }
    if let Some(t) = &mut retry {
        *t = (*t).max(provider::now() + 30 * (1 << attempts));
    }
    let text = serde_json::to_string(&(&patch, retry, attempts + 1))?;
    s.lib.db.write(|c| {
        c.execute(
            "INSERT OR REPLACE INTO medic_catalogue VALUES(?,?,unixepoch()+86400)",
            params![key, text],
        )
    })?;
    Ok((patch, retry))
}
// Don't keep a complete, tagged album waiting for an optional service.
// A missing credit or genre can still benefit from a delayed lookup.
fn sufficient(raw: &RawTrack, p: &Patch, policy: &Policy) -> bool {
    (!policy.repair
        || ((!raw.title.is_empty() || p.title.is_some())
            && (!raw.artists.is_empty() || p.artist.is_some())
            && (!raw.album.is_empty() || p.album.is_some())))
        && (!policy.genres || !raw.genres.is_empty() || p.genre.is_some())
}
async fn perform(s: Arc<Server>, task: Task, pol: Policy) -> Result<()> {
    let Task {
        id,
        path,
        size,
        ns,
        action,
        attempts,
        mut patch,
    } = task;
    writer::validate(&s, id, &path)?;
    let current = writer::stamp(&path)?;
    if action == "publishing" {
        let expected = s.lib.db.read(|c| {
            c.query_row(
                "SELECT stage_size,stage_ns FROM medic_work WHERE id=?",
                [id],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
        })?;
        if expected != current {
            return Err("Interrupted before replacement. Review original and backup.".into());
        }
        s.lib.db.write(|c| {
            c.execute(
                "DELETE FROM medic_layers WHERE path=?",
                [path.to_string_lossy()],
            )
        })?;
        let updated = {
            let _files = s.scan.file_changes.lock();
            scan::refresh(&s.lib, &super::roots(&s), &[path])
        };
        if !updated {
            return Err("Could not update the index after interrupted publication".into());
        }
        s.invalidate_views();
        s.lib.db.write(|c| {
            c.execute(
                "UPDATE medic_work SET status='done',size=?,ns=?,changed=unixepoch() WHERE id=?",
                params![current.0 as i64, current.1, id],
            )
        })?;
        return Ok(());
    }
    let automatic = patch.auto_import;
    if automatic && matches!(action.as_str(), "pending" | "deferred" | "write") {
        let current_policy = policy(&s);
        patch.for_import(&current_policy);
        if !current_policy.incoming || (action == "write" && patch.empty()) {
            s.lib.db.write(|c| {
                c.execute(
                    "DELETE FROM medic_work WHERE id=? AND status=? AND ns=?",
                    params![id, action, ns],
                )
            })?;
            return Ok(());
        }
        if current != (size, ns) {
            return Err("Import changed before automatic tagging".into());
        }
    }
    if action != "pending" && action != "deferred" {
        if patch.empty() && !matches!(action.as_str(), "remove" | "undo") {
            return Err("No approved changes for this track".into());
        }
        // Tag codecs can allocate a full file during the final save.
        // Bound concurrent staging by total input size as well as worker count.
        static MEMORY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(192);
        let permits = size.div_ceil(1024 * 1024).clamp(1, 192) as u32;
        let _budget = MEMORY.acquire_many(permits).await?;
        return tokio::task::spawn_blocking(move || {
            writer::apply(&s, id, &path, (size, ns), &patch, &pol, &action)
        })
        .await?;
    }
    if size != current.0 || ns / 1_000_000_000 != current.1 / 1_000_000_000 {
        return Err("Source changed. Rescan before retrying.".into());
    }
    let src = path.clone();
    let mut raw =
        tokio::task::spawn_blocking(move || scan::read_file(&src, size, ns / 1_000_000_000))
            .await?;
    raw.id = Some(id);
    // Judge the song by its edited details, even before they're in the file.
    if let Some(edit) = crate::library::tagqueue::waiting(&s.lib, &path) {
        edit.apply(&mut raw);
    }
    let seed = Patch {
        auto_import: automatic,
        analysis: if ns == current.1 && pol.analysis && pol.mtg {
            patch.analysis
        } else {
            None
        },
        ..Default::default()
    };
    let (mut p, wait) = enrich::plan(&s, &raw, &pol, Some(id), seed).await;
    if writer::stamp(&path)? != current {
        return Err("Changed while analysing".into());
    }
    if pol.repair
        && raw.album.trim().is_empty()
        && p.album.is_none()
        && !raw
            .album_artists
            .iter()
            .any(|a| a.eq_ignore_ascii_case("Various Artists"))
    {
        p.review = true;
        p.evidence
            .push("Missing album. Choose an edition or file as a singleton.".into());
    }
    if pol.checks.unnumbered_discs && p.disc.is_none() {
        let lib = s.lib.clone();
        let file = path.clone();
        if let Some(disc) =
            tokio::task::spawn_blocking(move || super::disc_hint(&lib, id, &file)).await?
            && disc != u32::from(raw.disc)
        {
            p.disc = Some(disc as u16);
            p.evidence.push("Disc number from the file name".into());
        }
    }
    if raw.duration_ms == 0 {
        p.review = true;
        p.evidence
            .push("Audio or tags could not be read safely.".into());
    }
    if automatic {
        p.for_import(&policy(&s));
        // Filename-only guesses cannot displace an existing position.
        if p.position.is_none() && raw.track_no != 0 {
            p.track = None;
        }
    }
    let state = if wait.is_some() && attempts < 5 && !(automatic && sufficient(&raw, &p, &pol)) {
        "deferred"
    } else if automatic {
        if p.empty() { "unchanged" } else { "write" }
    } else if p.review || wait.is_some() || p.suggestion.is_some() {
        "review"
    } else if p.empty() {
        "unchanged"
    } else {
        "ready"
    };
    let reason = wait.filter(|_| state == "deferred" || !automatic).map(|_| {
        if attempts >= 5 {
            "Provider still unavailable. Review local results."
        } else {
            "Waiting for catalogue service"
        }
    });
    let retry = wait.filter(|_| state == "deferred").map_or(0, |t| {
        t.max(provider::now() + 30 * (1i64 << attempts.min(7)))
    });
    let txt = serde_json::to_string(&p)?;
    s.lib.db.write(|c|c.execute("UPDATE medic_work SET ns=?,patch=?,status=?,reason=?,attempts=attempts+1,retry=?,changed=unixepoch() WHERE id=? AND status=?",params![current.1,txt,state,reason,retry,id,action]))?;
    Ok(())
}
pub(super) async fn run(s: Arc<Server>) -> Result<()> {
    let mut failures = 0;
    loop {
        if paused(&s) {
            break;
        }
        let pol = policy(&s);
        // A single bounded inference worker keeps model memory independent of the write setting.
        let mut tasks = batch(&s, pol.writers)?;
        if pol.analysis
            && tasks
                .first()
                .is_some_and(|t| matches!(t.action.as_str(), "pending" | "deferred"))
        {
            tasks.truncate(1);
        }
        let width = tasks.len() as u32;
        if tasks.is_empty() {
            break;
        }
        let mut set = tokio::task::JoinSet::new();
        for task in tasks {
            if paused(&s) {
                break;
            }
            let id = task.id;
            let mut opt = pol.clone();
            if pol.mib_s > 0 {
                opt.mib_s = pol.mib_s.div_ceil(width);
            }
            let srv = s.clone();
            set.spawn(async move { (id, perform(srv, task, opt).await) });
            if pol.files_min > 0 {
                tokio::time::sleep(Duration::from_millis(60000 / pol.files_min as u64)).await;
            }
        }
        while let Some(r) = set.join_next().await {
            let (id, res) = r?;
            if let Err(e) = res {
                let reason = e.to_string();
                if reason.contains("No space left")
                    || reason.contains("Read-only file system")
                    || reason.contains("Permission denied")
                {
                    failures += 1;
                }
                s.lib.db.write(|c|c.execute("UPDATE medic_work SET status='failed',reason=?,changed=unixepoch() WHERE id=?",params![reason,id]))?;
            } else {
                failures = 0;
            }
        }
        if failures >= 5 {
            return Err("Storage failures. Check free space and permissions, then resume.".into());
        }
    }
    Ok(())
}
pub fn start(s: Arc<Server>) {
    let _ = s
        .lib
        .db
        .write(|c| c.execute("DELETE FROM medic_catalogue WHERE expires<=unixepoch()", []));
    provider::restore(&s);
    if s.lib.db.get_setting("medic.download").is_some() && policy(&s).mtg {
        install(s.clone());
    }
    tokio::spawn(async move {
        loop {
            if !paused(&s) && batch(&s, 1).is_ok_and(|v| !v.is_empty()) {
                BUSY.store(true, Ordering::SeqCst);
                if let Err(e) = run(s.clone()).await {
                    s.lib.db.set_setting("medic.error", Some(&e.to_string()));
                    s.lib.db.set_setting("medic.pause", Some("1"));
                }
                BUSY.store(false, Ordering::SeqCst);
                if !paused(&s) {
                    super::check(s.clone());
                }
            }
            tokio::select! {_ = WAKE.notified()=>{}, _ = tokio::time::sleep(Duration::from_secs(10))=>{}}
        }
    });
}
