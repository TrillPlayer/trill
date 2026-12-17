use super::*;
use crate::library::{
    self,
    query::{AlbumQuery, AlbumSort, ArtistQuery, TrackQuery},
};
use std::collections::BTreeMap;

pub(super) fn id(s: &str, prefix: char) -> Result<u32> {
    let n = s.strip_prefix(prefix).and_then(|v| v.parse::<u32>().ok()).ok_or(NOT_FOUND)?;
    if s != format!("{prefix}{n}") {
        return Err(NOT_FOUND);
    }
    Ok(n)
}
fn artist_ref((id, name): &(u32, String)) -> Value {
    json!({"id":format!("r{id}"),"name":name})
}
fn group(artists: Vec<Value>) -> Vec<Value> {
    let mut indexes = BTreeMap::<char, Vec<Value>>::new();
    for artist in artists {
        let initial = artist["name"]
            .as_str()
            .and_then(|n| n.chars().next())
            .filter(char::is_ascii_alphabetic)
            .map_or('#', |c| c.to_ascii_uppercase());
        indexes.entry(initial).or_default().push(artist);
    }
    indexes
        .into_iter()
        .map(|(name, artist)| json!({"name":name,"artist":artist}))
        .collect()
}

impl Request<'_> {
    pub(super) fn track(&self, s: &str) -> Result<TrackInfo> {
        self.server
            .lib
            .track(id(s, 't')?)
            .filter(|t| t.kind == Kind::Music)
            .ok_or(NOT_FOUND)
    }
    pub(super) fn album(&self, s: &str) -> Result<AlbumInfo> {
        self.server
            .lib
            .album(id(s, 'a')?)
            .filter(|a| a.kind == Kind::Music && a.tracks > 0)
            .ok_or(NOT_FOUND)
    }
    pub(super) fn cover(&self, s: &str) -> Result<u32> {
        if s.starts_with('a') {
            return self.album(s)?.art_track.ok_or(NOT_FOUND);
        }
        Ok(self.track(s)?.id)
    }
    pub(super) fn song(&self, t: &TrackInfo) -> Value {
        let name = t.artist_names();
        let mut v = json!({"id":format!("t{}",t.id),"title":t.title,"isDir":false,"isVideo":false,
      "type":"music","mediaType":"song","album":t.album,"artist":name,"displayArtist":name,
      "artists":t.artists.iter().map(artist_ref).collect::<Vec<_>>(),
      "albumArtists":t.album_artist.iter().map(artist_ref).collect::<Vec<_>>(),
      "displayAlbumArtist":t.album_artist.as_ref().map_or("",|a|a.1.as_str()),
      "duration":t.duration_ms/1000,"bitRate":t.bitrate_kbps,"size":t.size,"created":date(t.added.into()),
      "samplingRate":t.sample_rate,"bitDepth":t.bits,"channelCount":t.channels,
      "suffix":t.path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase(),
      "contentType":mobile::mime(t).unwrap_or("application/octet-stream"),
      "genre":t.genres.first().map_or("",|g|g.1.as_str()),
      "genres":t.genres.iter().map(|g|json!({"name":g.1})).collect::<Vec<_>>(),
      "explicitStatus":if t.explicit(){"explicit"}else{""},"coverArt":format!("t{}",t.id)});
        if let Some((artist, _)) = t.artists.first().or(t.album_artist.as_ref()) {
            v["artistId"] = json!(format!("r{artist}"))
        }
        if let Some(album) = t.album_id {
            v["albumId"] = json!(format!("a{album}"));
            v["parent"] = v["albumId"].clone()
        }
        for (key, n) in [("year", t.year), ("track", t.track_no), ("discNumber", t.disc)] {
            if n > 0 {
                v[key] = json!(n)
            }
        }
        if let Some((count, _)) = self.server.lib.stats_for(&t.path) {
            v["playCount"] = json!(count)
        }
        self.annotate(&mut v);
        v
    }
    pub(super) fn album_value(&self, a: &AlbumInfo, legacy: bool) -> Value {
        let mut v = json!({"id":format!("a{}",a.id),"name":a.title,"artist":a.artist,"displayArtist":a.artist,
     "artists":a.artist_id.into_iter().map(|id|json!({"id":format!("r{id}"),"name":a.artist})).collect::<Vec<_>>(),
     "songCount":a.tracks,"duration":a.duration_ms/1000,"created":date(a.added.into()),"isCompilation":a.compilation,
     "explicitStatus":if a.explicit{"explicit"}else{""}});
        if let Some(id) = a.artist_id {
            v["artistId"] = json!(format!("r{id}"))
        }
        if a.year > 0 {
            v["year"] = json!(a.year)
        }
        if let Some(t) = a.art_track {
            v["coverArt"] = json!(format!("t{t}"))
        }
        if legacy {
            v["isDir"] = json!(true);
            v["title"] = json!(a.title);
            v["album"] = json!(a.title);
            if let Some(id) = a.artist_id {
                v["parent"] = json!(format!("r{id}"))
            }
            v["mediaType"] = json!("album");
        }
        self.annotate(&mut v);
        v
    }
    pub(super) fn artist_rows(&self, ids: Option<&[u32]>) -> Result<Vec<Value>> {
        let mut result = self.server.lib.db.read(|c| {
            let mut st = c.prepare(
                "SELECT ar.id,ar.name,count(DISTINCT album),min(cover) FROM artists ar
                 JOIN (SELECT artist_id,id album,art_track cover FROM albums WHERE kind=0 AND tracks>0
                   UNION ALL SELECT ta.artist_id,t.album_id,NULL FROM track_artists ta
                     JOIN tracks t ON t.id=ta.track_id WHERE t.kind=0 AND ta.role=0)
                 ON ar.id=artist_id
                 WHERE ?1 OR ar.id IN rarray(?2) GROUP BY ar.id ORDER BY ar.sort,ar.id",
            )?;
            let filter = library::id_array(ids.unwrap_or_default());
            // rarray pointers must be bound by value, not through params! references.
            st.query_map((ids.is_none(), filter), |r| {
                let artist: u32 = r.get(0)?;
                let name: String = r.get(1)?;
                let count: u32 = r.get(2)?;
                let mut v = json!({"id":format!("r{artist}"),"name":name,"albumCount":count});
                if let Some(t) = r.get::<_, Option<u32>>(3)? {
                    v["coverArt"] = json!(format!("t{t}"));
                }
                Ok(v)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })?;
        for a in &mut result {
            self.annotate(a)
        }
        Ok(result)
    }
    pub(super) fn artist(&self, s: &str) -> Result<Value> {
        self.artist_rows(Some(&[id(s, 'r')?]))?.pop().ok_or(NOT_FOUND)
    }
    fn genre(&self) -> Result<u32> {
        let name = self.p.need("genre")?;
        Ok(self
            .server
            .lib
            .db
            .read(|c| {
                c.query_row("SELECT id FROM genres WHERE fold=?1", [library::fold(name)], |r| r.get(0))
                    .optional()
            })?
            .unwrap_or(0))
    }
    fn albums(&self, legacy: bool) -> Result<Vec<Value>> {
        let p = self.p;
        let lib = &self.server.lib;
        let (start, size) = p.page("size", "offset", 10, 500)?;
        let mut q = AlbumQuery {
            kind: Some(Kind::Music),
            ..Default::default()
        };
        let kind = p.need("type")?;
        let albums = match kind {
            "byYear" => {
                let from = p.need("fromYear")?.parse::<u16>().map_err(|_| INVALID)?;
                let to = p.need("toYear")?.parse::<u16>().map_err(|_| INVALID)?;
                q.sort = AlbumSort::Year;
                let mut rows = lib.albums(None, &q, 0, usize::MAX).1;
                if from > to {
                    rows.reverse()
                }
                rows.into_iter()
                    .filter(|a| (from.min(to)..=from.max(to)).contains(&a.year))
                    .skip(start)
                    .take(size)
                    .collect()
            }
            "frequent" | "highest" | "starred" => {
                let ids = match kind {
                    "frequent" => lib.db.read(|c| {
                        let mut st = c.prepare(&format!(
                            "SELECT t.album_id
                 FROM stats s {}
                 WHERE t.kind=0
                 AND t.album_id IS NOT NULL
                 AND s.plays>0
                 GROUP BY t.album_id
                 ORDER BY sum(s.plays) DESC,t.album_id
                 LIMIT ? OFFSET ?",
                            library::STATS_TRACK
                        ))?;
                        st.query_map(params![size as i64, start as i64], |r| r.get::<_, u32>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?,
                    _ => self.album_marks(kind == "starred").into_iter().skip(start).take(size).collect(),
                };
                ids.into_iter()
                    .filter_map(|i| lib.album(i))
                    .filter(|a| a.kind == Kind::Music)
                    .collect()
            }
            _ => {
                q.sort = match kind {
                    "random" => AlbumSort::Random,
                    "newest" => AlbumSort::New,
                    "recent" => AlbumSort::RecentlyPlayed,
                    "alphabeticalByArtist" => AlbumSort::Artist,
                    "alphabeticalByName" => AlbumSort::Title,
                    "byGenre" => {
                        q.genre = Some(self.genre()?);
                        AlbumSort::Title
                    }
                    _ => return Err(INVALID),
                };
                lib.albums(None, &q, start, size).1
            }
        };
        Ok(albums.iter().map(|a| self.album_value(a, legacy)).collect())
    }
    fn search(&self, legacy: bool) -> Result<Value> {
        let p = self.p;
        let term = match p.get("query") {
            Some(term) => term,
            // YesPlayMusic drops empty strings when encoding a search3 song page.
            None if !legacy && p.get("songCount").is_some() => "",
            None => return Err(MISSING),
        };
        if term.len() > 512 {
            return Err(INVALID);
        }
        let search = (!term.trim_matches(['"', ' ', '*']).is_empty()).then_some(term);
        let lib = &self.server.lib;
        let kind = Some(Kind::Music);
        let (i, n) = p.page("artistCount", "artistOffset", 20, 10000)?;
        let artists = if n == 0 {
            vec![]
        } else {
            let ids = lib
                .artists(
                    None,
                    &ArtistQuery {
                        kind,
                        search,
                        ..Default::default()
                    },
                    i,
                    n,
                )
                .1
                .into_iter()
                .map(|a| a.id)
                .collect::<Vec<_>>();
            self.artist_rows(Some(&ids))?
        };
        let (i, n) = p.page("albumCount", "albumOffset", 20, 10000)?;
        let albums = if n == 0 {
            vec![]
        } else {
            lib.albums(
                None,
                &AlbumQuery {
                    kind,
                    search,
                    ..Default::default()
                },
                i,
                n,
            )
            .1
            .iter()
            .map(|a| self.album_value(a, legacy))
            .collect::<Vec<_>>()
        };
        let (i, n) = p.page("songCount", "songOffset", 20, 10000)?;
        let songs = if n == 0 {
            vec![]
        } else {
            lib.tracks(
                None,
                &TrackQuery {
                    kind,
                    search,
                    ..Default::default()
                },
                i,
                n,
            )
            .1
            .iter()
            .map(|t| self.song(t))
            .collect::<Vec<_>>()
        };
        Ok(json!({"artist":artists,"album":albums,"song":songs}))
    }
    fn selection(&self, random: bool) -> Result<Vec<Value>> {
        let p = self.p;
        let genre = if random && p.get("genre").is_none() {
            None
        } else {
            Some(self.genre()?)
        };
        let from = p.num("fromYear", 0)?;
        let to = p.num("toYear", 65535)?;
        let (offset, n) = if random {
            (0, p.num("size", 10)?.min(500) as usize)
        } else {
            p.page("count", "offset", 10, 500)?
        };
        let lib = &self.server.lib;
        let ids = lib.db.read(|c| {
            let order = if random { "random()" } else { "t.sort,t.id" };
            let mut st = c.prepare(&format!(
                "SELECT t.id FROM tracks t WHERE t.kind=0 AND t.year BETWEEN ? AND ?
          AND (?3 IS NULL OR t.id IN (SELECT track_id FROM track_genres WHERE genre_id=?3)) ORDER BY {order} LIMIT ?4 OFFSET ?5"
            ))?;
            st.query_map(params![from, to, genre, n as i64, offset as i64], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<u32>>>()
        })?;
        Ok(lib.tracks_info(&ids).iter().map(|t| self.song(t)).collect())
    }
    pub(super) fn catalog(&self, method: &str) -> Result<Value> {
        let lib = &self.server.lib;
        let p = self.p;
        let data = match method {
            "getArtists" | "getIndexes" => {
                let last = lib.last_scan() * 1000;
                if method == "getIndexes"
                    && p.get("ifModifiedSince")
                        .and_then(|v| v.parse::<i64>().ok())
                        .is_some_and(|n| n > 0 && last > 0 && last <= n)
                {
                    return Ok(json!({}));
                }
                let indexes = group(self.artist_rows(None)?);
                if method == "getArtists" {
                    json!({"artists":{"ignoredArticles":"","index":indexes}})
                } else {
                    json!({"indexes":{"lastModified":last,"ignoredArticles":"","index":indexes}})
                }
            }
            "getArtist" | "getMusicDirectory" if p.need("id")?.starts_with('r') => {
                let s = p.need("id")?;
                let mut artist = self.artist(s)?;
                let legacy = method == "getMusicDirectory";
                let albums = lib
                    .albums(
                        None,
                        &AlbumQuery {
                            kind: Some(Kind::Music),
                            artist: Some(id(s, 'r')?),
                            ..Default::default()
                        },
                        0,
                        usize::MAX,
                    )
                    .1;
                artist[if legacy { "child" } else { "album" }] =
                    Value::Array(albums.iter().map(|a| self.album_value(a, legacy)).collect());
                if legacy {
                    json!({"directory":artist})
                } else {
                    json!({"artist":artist})
                }
            }
            "getArtist" => return Err(NOT_FOUND),
            "getAlbum" | "getMusicDirectory" => {
                let a = self.album(p.need("id")?)?;
                let legacy = method == "getMusicDirectory";
                let mut album = self.album_value(&a, legacy);
                let songs = lib
                    .tracks_info(&lib.album_track_ids(a.id))
                    .iter()
                    .filter(|t| t.kind == Kind::Music)
                    .map(|t| self.song(t))
                    .collect();
                album[if legacy { "child" } else { "song" }] = Value::Array(songs);
                if legacy {
                    json!({"directory":album})
                } else {
                    json!({"album":album})
                }
            }
            "getLyricsBySongId" => {
                let t = self.track(p.need("id")?)?;
                let lyrics = library::lyrics::read_track(&t.path)
                    .into_iter()
                    .map(|lyrics| {
                        let synced = !lyrics.synced.is_empty();
                        let lines: Vec<_> = if synced {
                            lyrics.synced.iter().map(|l| json!({"start":l.ms,"value":l.text})).collect()
                        } else {
                            lyrics.plain.lines().map(|s| json!({"value":s})).collect()
                        };
                        json!({"lang":"und","synced":synced,"line":lines})
                    })
                    .collect::<Vec<_>>();
                json!({"lyricsList":{"structuredLyrics":lyrics}})
            }
            "getSong" => json!({"song":self.song(&self.track(p.need("id")?)?)}),
            "getAlbumList2" => json!({"albumList2":{"album":self.albums(false)?}}),
            "getAlbumList" => json!({"albumList":{"album":self.albums(true)?}}),
            "search3" => json!({"searchResult3":self.search(false)?}),
            "search2" => json!({"searchResult2":self.search(true)?}),
            "getGenres" => {
                let genres = lib.db.read(|c| {
                    let mut st = c.prepare(
                        "SELECT g.name,count(*),count(DISTINCT t.album_id)
                 FROM genres g
                 JOIN track_genres tg ON tg.genre_id=g.id
                 JOIN tracks t ON t.id=tg.track_id
                 WHERE t.kind=0
                 GROUP BY g.id
                 ORDER BY g.fold",
                    )?;
                    st.query_map([], |r| {
                        Ok(json!({"value":r.get::<_,String>(0)?,"songCount":r.get::<_,u32>(1)?,"albumCount":r.get::<_,u32>(2)?}))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })?;
                json!({"genres":{"genre":genres}})
            }
            "getSongsByGenre" => json!({"songsByGenre":{"song":self.selection(false)?}}),
            "getRandomSongs" => json!({"randomSongs":{"song":self.selection(true)?}}),
            "getStarred" | "getStarred2" => self.starred(method == "getStarred")?,
            _ => return Err(Error(0, "Unsupported OpenSubsonic method")),
        };
        Ok(data)
    }
}
