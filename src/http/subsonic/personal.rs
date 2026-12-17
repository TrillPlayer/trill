use super::catalog::id;
use super::*;
use crate::{
    fields,
    state::{Favorite, SavedItem},
};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Marks {
    stars: HashMap<String, i64>,
    ratings: HashMap<String, u8>,
}

impl Request<'_> {
    fn marks(&self) -> &Marks {
        self.marks.get_or_init(|| {
            let mut marks = Marks::default();
            let key = self.user.key();
            let lib = &self.server.lib;
            let favorites: Vec<_> = self
                .server
                .state
                .lock()
                .favorites
                .iter()
                .filter(|f| f.player.as_ref() == Some(&key))
                .map(|f| f.url.clone())
                .collect();
            for url in favorites {
                let media = if let Some(a) = url.strip_prefix("trill:album:") {
                    format!("a{a}")
                } else if let Some(t) = fields::url_to_path(&url).and_then(|path| lib.find_track_by_path(&path)) {
                    format!("t{t}")
                } else {
                    continue;
                };
                marks.stars.insert(media, 0);
            }
            let _ = lib.db.read(|c| {
                let mut st = c.prepare("SELECT media,starred,rating FROM subsonic_marks WHERE user_id=?")?;
                let mut rows = st.query([self.user.id])?;
                while let Some(row) = rows.next()? {
                    let media: String = row.get(0)?;
                    if let Some(time) = row.get::<_, Option<i64>>(1)?
                        && (media.starts_with('r') || marks.stars.contains_key(&media))
                    {
                        marks.stars.insert(media.clone(), time);
                    }
                    if let Some(rating) = row.get::<_, Option<u8>>(2)? {
                        marks.ratings.insert(media, rating);
                    }
                }
                Ok(())
            });
            marks
        })
    }
    pub(super) fn annotate(&self, v: &mut Value) {
        let marks = self.marks();
        if let Some(t) = marks.stars.get(v["id"].as_str().unwrap_or("")) {
            v["starred"] = json!(date(*t))
        }
        if let Some(rating) = marks.ratings.get(v["id"].as_str().unwrap_or("")) {
            v["userRating"] = json!(rating)
        }
    }
    pub(super) fn album_marks(&self, star: bool) -> Vec<u32> {
        let mut items: Vec<(i64, u32)> = if star {
            self.marks()
                .stars
                .iter()
                .filter_map(|(k, v)| Some((-*v, id(k, 'a').ok()?)))
                .collect()
        } else {
            self.marks()
                .ratings
                .iter()
                .filter_map(|(k, v)| Some((-i64::from(*v), id(k, 'a').ok()?)))
                .collect()
        };
        items.sort_unstable();
        items.into_iter().map(|(_, i)| i).collect()
    }
    pub(super) fn starred(&self, legacy: bool) -> Result<Value> {
        let mut songs = Vec::new();
        let mut artist_ids = Vec::new();
        for s in self.marks().stars.keys() {
            if let Ok(i) = id(s, 'r') {
                artist_ids.push(i)
            } else if let Ok(t) = self.track(s) {
                songs.push(self.song(&t))
            }
        }
        let artists = if artist_ids.is_empty() {
            vec![]
        } else {
            self.artist_rows(Some(&artist_ids))?
        };
        let albums = self
            .album_marks(true)
            .into_iter()
            .filter_map(|i| self.server.lib.album(i))
            .filter(|a| a.kind == Kind::Music)
            .map(|a| self.album_value(&a, legacy))
            .collect::<Vec<_>>();
        let key = if legacy { "starred" } else { "starred2" };
        Ok(json!({(key):{"song":songs,"artist":artists,"album":albums}}))
    }
    pub(super) fn mark(&self, method: &str) -> Result<Value> {
        let p = self.p;
        let rating = if method == "setRating" {
            p.need("rating")?;
            let n = p.num("rating", 0)?;
            if n > 5 {
                return Err(INVALID);
            }
            Some(n)
        } else {
            None
        };
        let mut items = Vec::new();
        let key = self.user.key();
        for field in ["id", "albumId", "artistId"] {
            for s in p.all(field) {
                if (field == "albumId" && !s.starts_with('a')) || (field == "artistId" && !s.starts_with('r')) {
                    return Err(INVALID);
                }
                let fav = if s.starts_with('t') {
                    let t = self.track(s)?;
                    Some(Favorite {
                        title: t.title,
                        url: fields::track_url(&t.path),
                        player: Some(key.clone()),
                    })
                } else if s.starts_with('a') {
                    let a = self.album(s)?;
                    Some(Favorite {
                        title: a.title,
                        url: format!("trill:album:{}", a.id),
                        player: Some(key.clone()),
                    })
                } else {
                    self.artist(s)?;
                    None
                };
                items.push((s, fav))
            }
        }
        if items.is_empty() {
            return Err(MISSING);
        }
        let star = method == "star";
        self.server.lib.db.write(|c| {
            let tx = c.transaction()?;
            for (s, _) in &items {
                if let Some(n) = rating {
                    tx.execute(
                        "INSERT INTO subsonic_marks(user_id,media,rating)
                 VALUES(?,?,NULLIF(?,0))
                 ON CONFLICT(user_id,media)
                 DO UPDATE
                 SET rating=excluded.rating",
                        params![self.user.id, s, n],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO subsonic_marks(user_id,media,starred)
                 VALUES(?,?,?)
                 ON CONFLICT(user_id,media)
                 DO UPDATE
                 SET starred=excluded.starred",
                        params![self.user.id, s, star.then(now)],
                    )?;
                }
            }
            tx.commit()
        })?;
        if rating.is_none() {
            let mut state = self.server.state.lock();
            for (_, f) in items {
                if let Some(f) = f {
                    state.favorites.retain(|old| old.player != f.player || old.url != f.url);
                    if star {
                        state.favorites.push(f)
                    }
                }
            }
            self.server.mark_dirty()
        }
        Ok(json!({}))
    }

    // Batch lookups deduplicate tracks. Reassemble in queue order, including repeats.
    fn entries(&self, ids: &[u32]) -> Vec<Value> {
        let values = self
            .server
            .lib
            .tracks_info(ids)
            .iter()
            .filter(|t| t.kind == Kind::Music)
            .map(|t| (t.id, self.song(t)))
            .collect::<HashMap<_, _>>();
        ids.iter().filter_map(|i| values.get(i).cloned()).collect()
    }
    pub(super) fn queue(&self, method: &str) -> Result<Value> {
        let p = self.p;
        let db = &self.server.lib.db;
        if method == "savePlayQueue" {
            let ids = p.all("id").map(|s| id(s, 't')).collect::<Result<Vec<_>>>()?;
            let current = p.get("current").unwrap_or("");
            if !ids.is_empty() {
                if current.is_empty() {
                    return Err(MISSING);
                }
                if !ids.contains(&id(current, 't')?) {
                    return Err(INVALID);
                }
                if self.server.lib.tracks_info(&ids).iter().filter(|t| t.kind == Kind::Music).count()
                    != ids.iter().collect::<HashSet<_>>().len()
                {
                    return Err(NOT_FOUND);
                }
            }
            let position = match p.get("position") {
                Some("") => 0,
                _ => p.num("position", 0)?,
            };
            let data = json!({"current":current,"position":position,"changed":date(now()),"changedBy":p.need("c")?,"ids":ids});
            db.write(|c| {
                if ids.is_empty() {
                    c.execute("DELETE FROM subsonic_queues WHERE user_id=?", [self.user.id])
                } else {
                    c.execute(
                        "INSERT OR REPLACE INTO subsonic_queues VALUES(?,?)",
                        params![self.user.id, data.to_string()],
                    )
                }
            })?;
            return Ok(json!({}));
        }
        let Some(s) = db.read(|c| {
            c.query_row("SELECT queue FROM subsonic_queues WHERE user_id=?", [self.user.id], |r| {
                r.get::<_, String>(0)
            })
            .optional()
        })?
        else {
            return Ok(json!({}));
        };
        let mut q: Value = serde_json::from_str(&s).map_err(|_| INTERNAL)?;
        let ids: Vec<u32> =
            serde_json::from_value(q.as_object_mut().ok_or(INTERNAL)?.remove("ids").ok_or(INTERNAL)?).map_err(|_| INTERNAL)?;
        let entries = self.entries(&ids);
        if entries.is_empty() {
            return Ok(json!({}));
        }
        if !entries.iter().any(|t| t["id"] == q["current"]) {
            q["current"] = entries[0]["id"].clone();
            q["position"] = json!(0)
        }
        q["username"] = json!(self.user.name);
        q["entry"] = Value::Array(entries);
        Ok(json!({"playQueue":q}))
    }

    fn playlist(&self, number: i64, details: bool) -> Result<Value> {
        let db = &self.server.lib.db;
        let (name, created, changed, raw) = db
            .read(|c| {
                c.query_row(
                    "SELECT name,created,changed,items
                 FROM saved_playlists
                 JOIN playlist_dates USING(id)
                 WHERE user_id=?
                 AND id=?",
                    params![self.user.id, number],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
                .optional()
            })?
            .ok_or(NOT_FOUND)?;
        let items: Vec<SavedItem> = serde_json::from_str(&raw).map_err(|_| INTERNAL)?;
        let ids = items
            .iter()
            .filter_map(|item| match item.to_item(&self.server.lib)? {
                crate::queue::Item::Track(i) => Some(i),
                _ => None,
            })
            .collect::<Vec<_>>();
        let entries = self.entries(&ids);
        let duration: u64 = entries.iter().filter_map(|t| t["duration"].as_u64()).sum();
        let mut v = json!({"id":number.to_string(),"name":name,"owner":self.user.name,"public":false,
       "songCount":entries.len(),"duration":duration,"created":date(created),"changed":date(changed),"readonly":items.len()!=entries.len()});
        if let Some(first) = entries.first() {
            v["coverArt"] = first["coverArt"].clone()
        }
        if details {
            v["entry"] = Value::Array(entries)
        }
        Ok(v)
    }
    pub(super) fn playlists(&self, method: &str) -> Result<Value> {
        let p = self.p;
        let user = self.user.id;
        let db = &self.server.lib.db;
        if p.get("username").is_some_and(|u| u != self.user.name) {
            return Err(DENIED);
        }
        if method == "getPlaylists" {
            let ids = db.read(|c| {
                c.prepare("SELECT id FROM saved_playlists WHERE user_id=? ORDER BY name,id")?
                    .query_map([user], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()
            })?;
            let lists = ids.into_iter().map(|i| self.playlist(i, false)).collect::<Result<Vec<_>>>()?;
            return Ok(json!({"playlists":{"playlist":lists}}));
        }
        let create = method == "createPlaylist";
        let param = if create || method == "updatePlaylist" { "playlistId" } else { "id" };
        let number = p.get(param).map(|v| v.parse::<i64>().map_err(|_| INVALID)).transpose()?;
        if !create && number.is_none() {
            return Err(MISSING);
        }
        let mut name = p.get("name").map(str::trim).unwrap_or("").to_string();
        let mut items = Vec::new();
        let mut original = String::new();
        if let Some(i) = number {
            let existing = self.playlist(i, method == "getPlaylist")?;
            if method == "getPlaylist" {
                return Ok(json!({"playlist":existing}));
            }
            if existing["readonly"] == true {
                return Err(DENIED);
            }
            if method == "deletePlaylist" {
                users::delete_playlist(db, user, i).map_err(|_| NOT_FOUND)?;
                return Ok(json!({}));
            }
            if p.get("name").is_none() {
                name = existing["name"].as_str().ok_or(INTERNAL)?.to_owned()
            }
            let saved = users::playlist_items(db, user, i).map_err(|_| NOT_FOUND)?;
            original = serde_json::to_string(&saved).map_err(|_| INTERNAL)?;
            if !create {
                let remove = p
                    .all("songIndexToRemove")
                    .map(|v| v.parse::<usize>().map_err(|_| INVALID))
                    .collect::<Result<HashSet<_>>>()?;
                if remove.iter().any(|&n| n >= saved.len()) {
                    return Err(INVALID);
                }
                items = saved
                    .into_iter()
                    .enumerate()
                    .filter_map(|(n, item)| (!remove.contains(&n)).then_some(item))
                    .collect();
            }
        }
        if name.is_empty() {
            return Err(MISSING);
        }
        if name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err(INVALID);
        }
        if p.flag("public", false)? || p.get("comment").is_some_and(|s| !s.is_empty()) {
            return Err(DENIED);
        }
        for s in p.all(if create { "songId" } else { "songIdToAdd" }) {
            items.push(SavedItem::Path(self.track(s)?.path.to_string_lossy().into_owned()));
        }
        if items.len() > 10_000 {
            return Err(Error(0, "Playlist is too large"));
        }
        let encoded = serde_json::to_string(&items).map_err(|_| INTERNAL)?;
        let i = db
            .write(|c| {
                if let Some(i) = number {
                    let changed = c.execute(
                        "UPDATE saved_playlists
                 SET name=?,items=?
                 WHERE id=?
                 AND user_id=?
                 AND items=?",
                        params![name, encoded, i, user, original],
                    )?;
                    if changed == 0 {
                        return Err(rusqlite::Error::QueryReturnedNoRows);
                    }
                    Ok(i)
                } else {
                    c.execute(
                        "INSERT INTO saved_playlists(user_id,name,items) SELECT id,?,?
                 FROM users
                 WHERE id=?",
                        params![name, encoded, user],
                    )?;
                    Ok(c.last_insert_rowid())
                }
            })
            .map_err(|_| Error(0, "Playlist changed or name already in use"))?;
        if create {
            Ok(json!({"playlist":self.playlist(i,true)?}))
        } else {
            Ok(json!({}))
        }
    }
}
