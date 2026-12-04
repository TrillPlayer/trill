//! Builds an immutable [`Library`] snapshot from raw scanned tracks.

use super::*;
use std::collections::HashMap;

/// A track as read from disk, with owned strings. Only exists transiently
/// during a scan.
#[derive(Clone, Debug, Default)]
pub struct RawTrack {
    pub id: Option<TrackId>,
    pub path: PathBuf,
    pub title: String,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub composers: Vec<String>,
    pub album: String,
    pub genres: Vec<String>,
    pub track_no: u16,
    pub disc: u16,
    pub year: u16,
    pub duration_ms: u32,
    pub sample_rate: u32,
    pub bitrate_kbps: u16,
    pub bits: u8,
    pub channels: u8,
    pub format: Option<Format>,
    pub explicit: Option<bool>,
    pub compilation: bool,
    pub rg_track: i16,
    pub rg_album: i16,
    pub size: u64,
    pub mtime: i64,
    pub added: u32,
}

impl Library {
    /// Convert a live track back to raw form (used by incremental rescans).
    pub fn to_raw(&self, id: TrackId) -> Option<RawTrack> {
        let t = self.track(id)?;
        let album = self.album(t.album);
        let names = |csr: &Csr| -> Vec<String> {
            csr.row(id).iter().filter_map(|a| self.artist(*a)).map(|a| self.s(a.name).to_string()).collect()
        };
        Some(RawTrack {
            id: Some(id),
            path: self.track_path(id)?,
            title: self.s(t.title).to_string(),
            artists: names(&self.track_artists),
            album_artists: match album {
                Some(a) if a.artist_from_tag => {
                    self.artist(a.artist).map(|x| vec![self.s(x.name).to_string()]).unwrap_or_default()
                }
                _ => vec![],
            },
            composers: names(&self.track_composers),
            album: album.filter(|a| a.title_from_tag).map(|a| self.s(a.title).to_string()).unwrap_or_default(),
            genres: self
                .track_genres
                .row(id)
                .iter()
                .filter_map(|g| self.genre(*g))
                .map(|g| self.s(g.name).to_string())
                .collect(),
            track_no: t.track_no,
            disc: t.disc,
            year: t.year,
            duration_ms: t.duration_ms,
            sample_rate: t.sample_rate,
            bitrate_kbps: t.bitrate_kbps,
            bits: t.bits,
            channels: t.channels,
            format: Some(t.format),
            explicit: if t.flags & flags::EXPLICIT != 0 {
                Some(true)
            } else if t.flags & flags::CLEAN != 0 {
                Some(false)
            } else {
                None
            },
            compilation: t.flags & flags::COMPILATION != 0,
            rg_track: t.rg_track,
            rg_album: t.rg_album,
            size: t.size,
            mtime: t.mtime,
            added: t.added,
        })
    }
}

fn is_disc_dir(name: &str) -> bool {
    let f = fold(name).replace(' ', "");
    for p in ["cd", "disc", "disk", "side"] {
        if let Some(rest) = f.strip_prefix(p)
            && !rest.is_empty() && rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_alphanumeric()) {
                return true;
            }
    }
    false
}

struct Pool {
    interner: Interner,
    map: HashMap<String, StrId>,
}
impl Pool {
    fn id(&mut self, s: &str) -> StrId {
        if s.is_empty() {
            return 0;
        }
        if let Some(id) = self.map.get(s) {
            return *id;
        }
        let id = self.interner.push(s);
        self.map.insert(s.to_string(), id);
        id
    }
}

/// Stable-id allocator: reuses ids from the previous snapshot by key.
struct Ids {
    map: HashMap<String, u32>,
    next: u32,
}
impl Ids {
    fn get(&mut self, key: &str) -> (u32, bool) {
        if let Some(id) = self.map.get(key) {
            return (*id, false);
        }
        let id = self.next;
        self.next += 1;
        self.map.insert(key.to_string(), id);
        (id, true)
    }
}

fn album_key(title_fold: &str, aa_fold: &str, dir: &Path) -> String {
    format!("{title_fold}\0{aa_fold}\0{}", dir.display())
}

pub fn build(roots: &[PathBuf], mut raws: Vec<RawTrack>, old: Option<&Library>) -> Library {
    let mut pool = Pool { interner: Interner::new(), map: HashMap::new() };

    // ---- seed stable ids from the old snapshot
    let mut artist_ids = Ids { map: HashMap::new(), next: 0 };
    let mut genre_ids = Ids { map: HashMap::new(), next: 0 };
    let mut album_ids = Ids { map: HashMap::new(), next: 0 };
    let mut next_track: u32 = 0;
    if let Some(o) = old {
        for (i, a) in o.artists.iter().enumerate() {
            if a.name != 0 {
                artist_ids.map.insert(o.s(a.fold).to_string(), i as u32);
            }
        }
        artist_ids.next = o.artists.len() as u32;
        for (i, g) in o.genres.iter().enumerate() {
            if g.name != 0 {
                genre_ids.map.insert(o.s(g.fold).to_string(), i as u32);
            }
        }
        genre_ids.next = o.genres.len() as u32;
        for (i, a) in o.albums.iter().enumerate() {
            if a.title == 0 && a.artist == NONE {
                continue;
            }
            let aa = if a.artist_from_tag { o.artist(a.artist).map(|x| o.s(x.fold)).unwrap_or("") } else { "" };
            let tf = if a.title_from_tag { o.s(a.fold) } else { "" };
            album_ids.map.insert(album_key(tf, aa, &o.dir_path(a.dir)), i as u32);
        }
        album_ids.next = o.albums.len() as u32;
        next_track = o.tracks.len() as u32;
    }
    // "Various Artists" always exists.
    let (various, _) = artist_ids.get("various artists");

    // ---- directories
    let mut dirs: Vec<Dir> = Vec::new();
    let mut dir_map: HashMap<PathBuf, DirId> = HashMap::new();
    let mut root_ids = Vec::new();
    for r in roots {
        let id = dirs.len() as DirId;
        dirs.push(Dir { parent: NONE, name: pool.id(&r.to_string_lossy()) });
        dir_map.insert(r.clone(), id);
        root_ids.push(id);
    }
    fn dir_id(p: &Path, dirs: &mut Vec<Dir>, map: &mut HashMap<PathBuf, DirId>, pool: &mut Pool) -> DirId {
        if let Some(id) = map.get(p) {
            return *id;
        }
        let parent = match p.parent() {
            Some(pp) if pp != p => dir_id(pp, dirs, map, pool),
            _ => NONE,
        };
        let name = if parent == NONE {
            p.to_string_lossy().to_string()
        } else {
            p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
        };
        let id = dirs.len() as DirId;
        dirs.push(Dir { parent, name: pool.id(&name) });
        map.insert(p.to_path_buf(), id);
        id
    }

    // ---- track ids
    raws.sort_by(|a, b| a.path.cmp(&b.path));
    for r in raws.iter_mut() {
        if r.id.is_none() {
            r.id = Some(next_track);
            next_track += 1;
        }
    }
    let ntracks = raws.iter().map(|r| r.id.unwrap() + 1).max().unwrap_or(0).max(next_track) as usize;

    // ---- albums: group tracks
    struct AlbumAcc {
        title: String,
        title_from_tag: bool,
        aa_tag: Option<String>,
        dir: DirId,
        dir_path: PathBuf,
        tracks: Vec<usize>, // indices into raws
        compilation: bool,
    }
    let mut album_groups: HashMap<String, AlbumAcc> = HashMap::new();
    let mut track_dir: Vec<DirId> = Vec::with_capacity(raws.len());
    for (i, r) in raws.iter().enumerate() {
        let parent = r.path.parent().unwrap_or(Path::new("/"));
        let d = dir_id(parent, &mut dirs, &mut dir_map, &mut pool);
        track_dir.push(d);
        let mut root_dir = parent.to_path_buf();
        if parent.file_name().map(|n| is_disc_dir(&n.to_string_lossy())).unwrap_or(false)
            && let Some(pp) = parent.parent() {
                root_dir = pp.to_path_buf();
            }
        let (title, from_tag) = if r.album.trim().is_empty() {
            (root_dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "No Album".into()), false)
        } else {
            (r.album.trim().to_string(), true)
        };
        let aa = r.album_artists.first().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let title_fold = if from_tag { fold(&title) } else { String::new() };
        let key = album_key(&title_fold, &aa.as_deref().map(fold).unwrap_or_default(), &root_dir);
        let acc = album_groups.entry(key).or_insert_with(|| AlbumAcc {
            title,
            title_from_tag: from_tag,
            aa_tag: aa,
            dir: NONE,
            dir_path: root_dir.clone(),
            tracks: vec![],
            compilation: false,
        });
        acc.tracks.push(i);
        acc.compilation |= r.compilation;
    }
    for acc in album_groups.values_mut() {
        acc.dir = dir_id(&acc.dir_path.clone(), &mut dirs, &mut dir_map, &mut pool);
    }

    // ---- artists & genres
    let mut artists: Vec<Option<Artist>> = Vec::new();
    let mut artist_id = |name: &str, pool: &mut Pool, artists: &mut Vec<Option<Artist>>| -> ArtistId {
        let f = fold(name);
        let key = if f.is_empty() { name.to_lowercase() } else { f.clone() };
        let (id, _) = artist_ids.get(&key);
        if artists.len() <= id as usize {
            artists.resize(id as usize + 1, None);
        }
        if artists[id as usize].is_none() {
            artists[id as usize] =
                Some(Artist { name: pool.id(name), fold: pool.id(&key), sort: pool.id(&sort_key(name)) });
        }
        id
    };
    artist_id("Various Artists", &mut pool, &mut artists);

    let mut genres: Vec<Option<Genre>> = Vec::new();
    let mut genre_id = |name: &str, pool: &mut Pool, genres: &mut Vec<Option<Genre>>| -> GenreId {
        let f = fold(name);
        let key = if f.is_empty() { name.to_lowercase() } else { f };
        let (id, _) = genre_ids.get(&key);
        if genres.len() <= id as usize {
            genres.resize(id as usize + 1, None);
        }
        if genres[id as usize].is_none() {
            genres[id as usize] = Some(Genre { name: pool.id(name), fold: pool.id(&key) });
        }
        id
    };

    let mut t_artists: Vec<Vec<u32>> = vec![Vec::new(); ntracks];
    let mut t_composers: Vec<Vec<u32>> = vec![Vec::new(); ntracks];
    let mut t_genres: Vec<Vec<u32>> = vec![Vec::new(); ntracks];
    for r in raws.iter_mut() {
        if r.artists.iter().all(|a| a.trim().is_empty()) {
            r.artists = if r.album_artists.is_empty() { vec!["No Artist".to_string()] } else { r.album_artists.clone() };
        }
    }
    for r in raws.iter() {
        let id = r.id.unwrap() as usize;
        for a in r.artists.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let aid = artist_id(a, &mut pool, &mut artists);
            if !t_artists[id].contains(&aid) {
                t_artists[id].push(aid);
            }
        }
        for a in r.composers.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let aid = artist_id(a, &mut pool, &mut artists);
            if !t_composers[id].contains(&aid) {
                t_composers[id].push(aid);
            }
        }
        for g in r.genres.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let gid = genre_id(g, &mut pool, &mut genres);
            if !t_genres[id].contains(&gid) {
                t_genres[id].push(gid);
            }
        }
    }

    // ---- finalize albums
    let mut albums: Vec<Option<Album>> = Vec::new();
    let mut album_track_lists: Vec<Vec<u32>> = Vec::new();
    let mut track_album: Vec<AlbumId> = vec![NONE; ntracks];
    let mut album_groups: Vec<(String, AlbumAcc)> = album_groups.into_iter().collect();
    album_groups.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, acc) in album_groups.into_iter() {
        let (aid, _) = album_ids.get(&key);
        let aid = aid as usize;
        if albums.len() <= aid {
            albums.resize(aid + 1, None);
            album_track_lists.resize(aid + 1, Vec::new());
        }
        let mut tracks = acc.tracks;
        tracks.sort_by(|&a, &b| {
            let (ra, rb) = (&raws[a], &raws[b]);
            (ra.disc, ra.track_no, ra.path.file_name()).cmp(&(rb.disc, rb.track_no, rb.path.file_name()))
        });
        // Album artist resolution.
        let (artist, from_tag, compilation) = if let Some(aa) = &acc.aa_tag {
            let id = artist_id(aa, &mut pool, &mut artists);
            (id, true, acc.compilation || id == various)
        } else {
            let first = t_artists[raws[tracks[0]].id.unwrap() as usize].first().copied();
            let same = tracks.iter().all(|&i| t_artists[raws[i].id.unwrap() as usize].first().copied() == first);
            match first {
                Some(a) if same && !acc.compilation => (a, false, false),
                _ if tracks.len() == 1 && first.is_some() => (first.unwrap(), false, false),
                _ => (various, false, true),
            }
        };
        let year = tracks.iter().map(|&i| raws[i].year).filter(|y| *y > 0).min().unwrap_or(0);
        let discs = tracks.iter().map(|&i| raws[i].disc).max().unwrap_or(0).max(1);
        let added = tracks.iter().map(|&i| raws[i].added).max().unwrap_or(0);
        let duration_ms = tracks.iter().map(|&i| raws[i].duration_ms).sum();
        let explicit = tracks.iter().any(|&i| raws[i].explicit == Some(true));
        albums[aid] = Some(Album {
            title: pool.id(&acc.title),
            fold: pool.id(&fold(&acc.title)),
            sort: pool.id(&sort_key(&acc.title)),
            artist,
            year,
            discs,
            compilation,
            explicit,
            dir: acc.dir,
            added,
            duration_ms,
            artist_from_tag: from_tag,
            title_from_tag: acc.title_from_tag,
        });
        let ids: Vec<u32> = tracks.iter().map(|&i| raws[i].id.unwrap()).collect();
        for &t in &ids {
            track_album[t as usize] = aid as u32;
        }
        album_track_lists[aid] = ids;
    }

    // ---- tracks
    let mut tracks: Vec<Track> = (0..ntracks)
        .map(|_| Track {
            dir: NONE,
            file: 0,
            title: 0,
            fold: 0,
            album: NONE,
            track_no: 0,
            disc: 0,
            year: 0,
            bits: 0,
            channels: 0,
            duration_ms: 0,
            sample_rate: 0,
            bitrate_kbps: 0,
            rg_track: RG_NONE,
            rg_album: RG_NONE,
            format: Format::Other,
            flags: flags::REMOVED,
            size: 0,
            mtime: 0,
            added: 0,
        })
        .collect();
    let mut dir_track_lists: Vec<Vec<u32>> = Vec::new();
    for (i, r) in raws.iter().enumerate() {
        let id = r.id.unwrap() as usize;
        let mut fl = 0u8;
        match r.explicit {
            Some(true) => fl |= flags::EXPLICIT,
            Some(false) => fl |= flags::CLEAN,
            None => {}
        }
        if r.compilation {
            fl |= flags::COMPILATION;
        }
        let file = r.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let title_src = if r.title.trim().is_empty() {
            Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
        } else {
            r.title.trim().to_string()
        };
        tracks[id] = Track {
            dir: track_dir[i],
            file: pool.interner.push(&file),
            title: pool.id(&title_src),
            fold: pool.id(&fold(&title_src)),
            album: track_album[id],
            track_no: r.track_no,
            disc: r.disc,
            year: r.year,
            bits: r.bits,
            channels: r.channels,
            duration_ms: r.duration_ms,
            sample_rate: r.sample_rate,
            bitrate_kbps: r.bitrate_kbps,
            rg_track: r.rg_track,
            rg_album: r.rg_album,
            format: r.format.unwrap_or(Format::Other),
            flags: fl,
            size: r.size,
            mtime: r.mtime,
            added: r.added,
        };
        let d = track_dir[i] as usize;
        if dir_track_lists.len() <= d {
            dir_track_lists.resize(d + 1, Vec::new());
        }
        dir_track_lists[d].push(id as u32);
    }
    dir_track_lists.resize(dirs.len(), Vec::new());
    drop(raws);

    // ---- placeholders for vanished ids
    let artists: Vec<Artist> =
        artists.into_iter().map(|a| a.unwrap_or(Artist { name: 0, fold: 0, sort: 0 })).collect();
    let genres: Vec<Genre> = genres.into_iter().map(|g| g.unwrap_or(Genre { name: 0, fold: 0 })).collect();
    let mut albums: Vec<Album> = albums
        .into_iter()
        .map(|a| {
            a.unwrap_or(Album {
                title: 0,
                fold: 0,
                sort: 0,
                artist: NONE,
                year: 0,
                discs: 0,
                compilation: false,
                explicit: false,
                dir: NONE,
                added: 0,
                duration_ms: 0,
                artist_from_tag: false,
                title_from_tag: false,
            })
        })
        .collect();
    let nalbums = albums.len();
    album_track_lists.resize(nalbums, Vec::new());
    let _ = &mut albums;

    let s = |id: StrId| -> &str { pool.interner.get(id) };

    // ---- reverse relations
    let mut artist_album_lists: Vec<Vec<u32>> = vec![Vec::new(); artists.len()];
    let mut artist_track_lists: Vec<Vec<u32>> = vec![Vec::new(); artists.len()];
    let mut genre_album_lists: Vec<Vec<u32>> = vec![Vec::new(); genres.len()];
    let mut genre_track_lists: Vec<Vec<u32>> = vec![Vec::new(); genres.len()];
    let mut in_browse = vec![false; artists.len()];
    for (aid, tl) in album_track_lists.iter().enumerate() {
        if tl.is_empty() {
            continue;
        }
        let aa = albums[aid].artist;
        if aa != NONE {
            artist_album_lists[aa as usize].push(aid as u32);
            in_browse[aa as usize] = true;
        }
        for &t in tl {
            for &a in &t_artists[t as usize] {
                in_browse[a as usize] = true;
                let l = &mut artist_album_lists[a as usize];
                if l.last() != Some(&(aid as u32)) {
                    l.push(aid as u32);
                }
                artist_track_lists[a as usize].push(t);
            }
            if aa != NONE && !t_artists[t as usize].contains(&aa) {
                artist_track_lists[aa as usize].push(t);
            }
            for &g in &t_genres[t as usize] {
                let l = &mut genre_album_lists[g as usize];
                if l.last() != Some(&(aid as u32)) {
                    l.push(aid as u32);
                }
                genre_track_lists[g as usize].push(t);
            }
        }
    }
    // Album artists listed under VA albums should not get the whole VA album in "their" list
    // unless they appear on it -- already handled since we only add track artists.
    let album_order = |a: &u32, b: &u32| {
        let (x, y) = (&albums[*a as usize], &albums[*b as usize]);
        (x.year, s(x.sort)).cmp(&(y.year, s(y.sort)))
    };
    for l in artist_album_lists.iter_mut().chain(genre_album_lists.iter_mut()) {
        l.sort_unstable();
        l.dedup();
        l.sort_by(album_order);
    }
    for l in artist_track_lists.iter_mut().chain(genre_track_lists.iter_mut()) {
        l.sort_unstable();
        l.dedup();
    }

    // ---- dir children
    let mut dir_child_lists: Vec<Vec<u32>> = vec![Vec::new(); dirs.len()];
    for (i, d) in dirs.iter().enumerate() {
        if d.parent != NONE {
            dir_child_lists[d.parent as usize].push(i as u32);
        }
    }
    for l in dir_child_lists.iter_mut() {
        l.sort_by(|a, b| s(dirs[*a as usize].name).to_lowercase().cmp(&s(dirs[*b as usize].name).to_lowercase()));
    }
    for l in dir_track_lists.iter_mut() {
        l.sort_by(|a, b| s(tracks[*a as usize].file).cmp(s(tracks[*b as usize].file)));
    }

    // ---- sort orders
    let mut albums_by_title: Vec<u32> =
        (0..nalbums as u32).filter(|a| !album_track_lists[*a as usize].is_empty()).collect();
    albums_by_title.sort_by(|a, b| {
        let (x, y) = (&albums[*a as usize], &albums[*b as usize]);
        s(x.sort).cmp(s(y.sort)).then(x.year.cmp(&y.year))
    });
    let mut artists_by_name: Vec<u32> = (0..artists.len() as u32)
        .filter(|a| {
            let i = *a as usize;
            artists[i].name != 0 && !artist_track_lists[i].is_empty()
        })
        .collect();
    // composers-only artists also go in artists_by_name
    let mut is_composer = vec![false; artists.len()];
    for l in &t_composers {
        for &a in l {
            is_composer[a as usize] = true;
        }
    }
    for (i, c) in is_composer.iter().enumerate() {
        if *c && artist_track_lists[i].is_empty() {
            artists_by_name.push(i as u32);
        }
    }
    let artist_cmp = |a: &u32, b: &u32| s(artists[*a as usize].sort).cmp(s(artists[*b as usize].sort));
    artists_by_name.sort_by(artist_cmp);
    let mut artists_browse: Vec<u32> = artists_by_name.iter().copied().filter(|a| in_browse[*a as usize]).collect();
    artists_browse.sort_by(artist_cmp);
    let mut genres_by_name: Vec<u32> =
        (0..genres.len() as u32).filter(|g| !genre_track_lists[*g as usize].is_empty()).collect();
    genres_by_name.sort_by(|a, b| s(genres[*a as usize].fold).cmp(s(genres[*b as usize].fold)));
    let mut tracks_by_title: Vec<u32> =
        (0..tracks.len() as u32).filter(|t| !tracks[*t as usize].removed()).collect();
    tracks_by_title.sort_by(|a, b| s(tracks[*a as usize].fold).cmp(s(tracks[*b as usize].fold)));
    let live_tracks = tracks_by_title.len() as u32;

    // Strip composer entries from the composer relation if same as artist (keeps it lean).
    let mut strings = pool.interner;
    strings.shrink();
    let mut lib = Library {
        generation: old.map(|o| o.generation + 1).unwrap_or(1),
        scanned_at: chrono::Utc::now().timestamp(),
        strings,
        roots: root_ids,
        dirs,
        tracks,
        albums,
        artists,
        genres,
        various,
        track_artists: Csr::from_lists(t_artists),
        track_genres: Csr::from_lists(t_genres),
        track_composers: Csr::from_lists(t_composers),
        album_tracks: Csr::from_lists(album_track_lists),
        artist_albums: Csr::from_lists(artist_album_lists),
        artist_tracks: Csr::from_lists(artist_track_lists),
        genre_albums: Csr::from_lists(genre_album_lists),
        genre_tracks: Csr::from_lists(genre_track_lists),
        dir_children: Csr::from_lists(dir_child_lists),
        dir_tracks: Csr::from_lists(dir_track_lists),
        albums_by_title,
        artists_by_name,
        artists_browse,
        genres_by_name,
        tracks_by_title,
        live_tracks,
    };
    lib.dirs.shrink_to_fit();
    lib
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(path: &str, title: &str, artist: &str, album: &str, aa: Option<&str>, n: u16) -> RawTrack {
        RawTrack {
            path: PathBuf::from(path),
            title: title.into(),
            artists: vec![artist.into()],
            album_artists: aa.map(|a| vec![a.to_string()]).unwrap_or_default(),
            album: album.into(),
            genres: vec!["Rock".into()],
            track_no: n,
            duration_ms: 1000,
            ..Default::default()
        }
    }

    #[test]
    fn grouping_and_stable_ids() {
        let roots = vec![PathBuf::from("/m")];
        let raws = vec![
            raw("/m/A/Album1/01.flac", "One", "Artist A", "Album1", None, 1),
            raw("/m/A/Album1/02.flac", "Two", "Artist A", "Album1", None, 2),
            raw("/m/Comp/CD1/01.flac", "X", "Artist B", "Comp", None, 1),
            raw("/m/Comp/CD2/01.flac", "Y", "Artist C", "Comp", None, 1),
            raw("/m/Hits1/01.mp3", "H1", "Artist B", "Greatest Hits", None, 1),
            raw("/m/Hits2/01.mp3", "H2", "Artist C", "Greatest Hits", None, 1),
        ];
        let lib = build(&roots, raws.clone(), None);
        let live_albums: Vec<_> = lib.albums_by_title.iter().map(|a| lib.s(lib.albums[*a as usize].title)).collect();
        assert_eq!(live_albums, vec!["Album1", "Comp", "Greatest Hits", "Greatest Hits"]);
        let comp = lib.albums_by_title[1];
        assert!(lib.albums[comp as usize].compilation);
        assert_eq!(lib.albums[comp as usize].artist, lib.various);
        assert_eq!(lib.album_tracks.row(comp).len(), 2);
        let p = lib.track_path(lib.album_tracks.row(comp)[0]).unwrap();
        assert_eq!(p, PathBuf::from("/m/Comp/CD1/01.flac"));
        assert_eq!(lib.find_track_by_path(&p), Some(lib.album_tracks.row(comp)[0]));

        // Rebuild with one track removed, one added: ids stable.
        let mut raws2: Vec<RawTrack> = (0..lib.tracks.len() as u32).filter_map(|i| lib.to_raw(i)).collect();
        let removed = raws2.remove(0);
        raws2.push(raw("/m/New/01.flac", "New", "Artist D", "New", None, 1));
        let lib2 = build(&roots, raws2, Some(&lib));
        assert!(lib2.track(removed.id.unwrap()).is_none());
        for t in 1..lib.tracks.len() as u32 {
            assert_eq!(lib.track_path(t), lib2.track_path(t));
            assert_eq!(lib.tracks[t as usize].album, lib2.tracks[t as usize].album);
        }
        assert_eq!(lib2.tracks.len(), lib.tracks.len() + 1);
        let a = lib.artists_by_name.iter().find(|a| lib.s(lib.artists[**a as usize].name) == "Artist C").unwrap();
        assert_eq!(lib2.s(lib2.artists[*a as usize].name), "Artist C");
    }
}
