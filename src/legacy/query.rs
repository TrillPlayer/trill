//! Library queries. Every query optionally takes a [`View`] which restricts the
//! visible set (used by per-player parental controls).

use super::*;

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct BitSet(Vec<u64>);

impl BitSet {
    pub fn new(n: usize) -> Self {
        BitSet(vec![0; n.div_ceil(64)])
    }
    #[inline]
    pub fn set(&mut self, i: u32) {
        let i = i as usize;
        if let Some(w) = self.0.get_mut(i / 64) {
            *w |= 1 << (i % 64);
        }
    }
    #[inline]
    pub fn get(&self, i: u32) -> bool {
        let i = i as usize;
        self.0.get(i / 64).map(|w| w & (1 << (i % 64)) != 0).unwrap_or(false)
    }
    pub fn count(&self) -> u32 {
        self.0.iter().map(|w| w.count_ones()).sum()
    }
}

/// A restricted view of the library.
pub struct View {
    pub generation: u64,
    pub tracks: BitSet,
    pub albums: BitSet,
    pub artists: BitSet,
    pub genres: BitSet,
}

impl View {
    pub fn build(lib: &Library, allow: impl Fn(TrackId, &Track) -> bool) -> View {
        let mut v = View {
            generation: lib.generation,
            tracks: BitSet::new(lib.tracks.len()),
            albums: BitSet::new(lib.albums.len()),
            artists: BitSet::new(lib.artists.len()),
            genres: BitSet::new(lib.genres.len()),
        };
        for (i, t) in lib.tracks.iter().enumerate() {
            let id = i as u32;
            if t.removed() || !allow(id, t) {
                continue;
            }
            v.tracks.set(id);
            if t.album != NONE {
                v.albums.set(t.album);
                if let Some(a) = lib.album(t.album)
                    && a.artist != NONE {
                        v.artists.set(a.artist);
                    }
            }
            for &a in lib.track_artists.row(id).iter().chain(lib.track_composers.row(id)) {
                v.artists.set(a);
            }
            for &g in lib.track_genres.row(id) {
                v.genres.set(g);
            }
        }
        v
    }
}

#[inline]
fn vis(view: Option<&View>, f: impl Fn(&View) -> bool) -> bool {
    view.map(f).unwrap_or(true)
}

/// Pre-folded search terms; matches when every word occurs in the key.
pub struct Terms(Vec<String>);
impl Terms {
    pub fn new(q: &str) -> Option<Terms> {
        let f = fold(q);
        let words: Vec<String> = f.split(' ').filter(|w| !w.is_empty()).map(|s| s.to_string()).collect();
        if words.is_empty() { None } else { Some(Terms(words)) }
    }
    #[inline]
    pub fn matches(&self, key: &str) -> bool {
        self.0.iter().all(|w| key.contains(w.as_str()))
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlbumSort {
    #[default]
    Title,
    Artist,
    Year,
    New,
    Random,
}

#[derive(Default)]
pub struct AlbumQuery<'a> {
    pub search: Option<&'a str>,
    pub artist: Option<ArtistId>,
    pub genre: Option<GenreId>,
    pub year: Option<u16>,
    pub compilation: Option<bool>,
    pub sort: AlbumSort,
}

pub fn albums(lib: &Library, view: Option<&View>, q: &AlbumQuery) -> Vec<AlbumId> {
    let terms = q.search.and_then(Terms::new);
    let base: &[u32] = if let Some(a) = q.artist {
        lib.artist_albums.row(a)
    } else if let Some(g) = q.genre {
        lib.genre_albums.row(g)
    } else {
        &lib.albums_by_title
    };
    let mut out: Vec<AlbumId> = base
        .iter()
        .copied()
        .filter(|&id| {
            let a = &lib.albums[id as usize];
            vis(view, |v| v.albums.get(id))
                && q.year.map(|y| a.year == y).unwrap_or(true)
                && q.compilation.map(|c| a.compilation == c).unwrap_or(true)
                && q.genre.map(|g| q.artist.is_none() || lib.genre_albums.row(g).contains(&id)).unwrap_or(true)
                && terms.as_ref().map(|t| t.matches(lib.s(a.fold))).unwrap_or(true)
        })
        .collect();
    let s = |id: &u32| lib.s(lib.albums[*id as usize].sort);
    match q.sort {
        AlbumSort::Title => {
            if q.artist.is_some() || q.genre.is_some() {
                out.sort_by(|a, b| s(a).cmp(s(b)));
            }
        }
        AlbumSort::Artist => out.sort_by(|a, b| {
            let (x, y) = (&lib.albums[*a as usize], &lib.albums[*b as usize]);
            let an = |al: &Album| lib.artist(al.artist).map(|ar| lib.s(ar.sort)).unwrap_or("");
            an(x).cmp(an(y)).then(x.year.cmp(&y.year)).then(lib.s(x.sort).cmp(lib.s(y.sort)))
        }),
        AlbumSort::Year => out.sort_by(|a, b| {
            let (x, y) = (&lib.albums[*a as usize], &lib.albums[*b as usize]);
            x.year.cmp(&y.year).then(lib.s(x.sort).cmp(lib.s(y.sort)))
        }),
        AlbumSort::New => out.sort_by(|a, b| lib.albums[*b as usize].added.cmp(&lib.albums[*a as usize].added)),
        AlbumSort::Random => fastrand::shuffle(&mut out),
    }
    out
}

#[derive(Default)]
pub struct ArtistQuery<'a> {
    pub search: Option<&'a str>,
    pub genre: Option<GenreId>,
    pub album: Option<AlbumId>,
    /// Include composer-only artists.
    pub all_roles: bool,
}

pub fn artists(lib: &Library, view: Option<&View>, q: &ArtistQuery) -> Vec<ArtistId> {
    let terms = q.search.and_then(Terms::new);
    if let Some(album) = q.album {
        let mut out: Vec<ArtistId> = Vec::new();
        if let Some(a) = lib.album(album)
            && a.artist != NONE {
                out.push(a.artist);
            }
        for &t in lib.album_tracks.row(album) {
            for &a in lib.track_artists.row(t) {
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        out.retain(|a| vis(view, |v| v.artists.get(*a)));
        return out;
    }
    if let Some(g) = q.genre {
        let mut seen = BitSet::new(lib.artists.len());
        let mut out = Vec::new();
        for &t in lib.genre_tracks.row(g) {
            if !vis(view, |v| v.tracks.get(t)) {
                continue;
            }
            for &a in lib.track_artists.row(t) {
                if !seen.get(a) {
                    seen.set(a);
                    out.push(a);
                }
            }
        }
        out.retain(|a| terms.as_ref().map(|t| t.matches(lib.s(lib.artists[*a as usize].fold))).unwrap_or(true));
        out.sort_by(|a, b| lib.s(lib.artists[*a as usize].sort).cmp(lib.s(lib.artists[*b as usize].sort)));
        return out;
    }
    let base = if q.all_roles || terms.is_some() { &lib.artists_by_name } else { &lib.artists_browse };
    base.iter()
        .copied()
        .filter(|&a| {
            vis(view, |v| v.artists.get(a))
                && terms.as_ref().map(|t| t.matches(lib.s(lib.artists[a as usize].fold))).unwrap_or(true)
        })
        .collect()
}

pub fn genres(lib: &Library, view: Option<&View>, search: Option<&str>) -> Vec<GenreId> {
    let terms = search.and_then(Terms::new);
    lib.genres_by_name
        .iter()
        .copied()
        .filter(|&g| {
            vis(view, |v| v.genres.get(g))
                && terms.as_ref().map(|t| t.matches(lib.s(lib.genres[g as usize].fold))).unwrap_or(true)
        })
        .collect()
}

pub fn years(lib: &Library, view: Option<&View>) -> Vec<u16> {
    let mut seen = [false; 3000];
    for &a in &lib.albums_by_title {
        if vis(view, |v| v.albums.get(a)) {
            let y = lib.albums[a as usize].year as usize;
            if y < seen.len() {
                seen[y] = true;
            }
        }
    }
    (0..seen.len()).rev().filter(|y| seen[*y]).map(|y| y as u16).collect()
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrackSort {
    #[default]
    Title,
    AlbumTrack,
    TrackNum,
    Random,
    New,
}

#[derive(Default)]
pub struct TrackQuery<'a> {
    pub search: Option<&'a str>,
    pub album: Option<AlbumId>,
    pub artist: Option<ArtistId>,
    pub genre: Option<GenreId>,
    pub year: Option<u16>,
    pub dir: Option<DirId>,
    pub sort: Option<TrackSort>,
}

pub fn tracks(lib: &Library, view: Option<&View>, q: &TrackQuery) -> Vec<TrackId> {
    let terms = q.search.and_then(Terms::new);
    let (base, natural): (&[u32], TrackSort) = if let Some(a) = q.album {
        (lib.album_tracks.row(a), TrackSort::AlbumTrack)
    } else if let Some(a) = q.artist {
        (lib.artist_tracks.row(a), TrackSort::AlbumTrack)
    } else if let Some(g) = q.genre {
        (lib.genre_tracks.row(g), TrackSort::AlbumTrack)
    } else if let Some(d) = q.dir {
        (lib.dir_tracks.row(d), TrackSort::TrackNum)
    } else {
        (&lib.tracks_by_title, TrackSort::Title)
    };
    let mut out: Vec<TrackId> = base
        .iter()
        .copied()
        .filter(|&id| {
            let t = &lib.tracks[id as usize];
            !t.removed()
                && vis(view, |v| v.tracks.get(id))
                && q.year.map(|y| t.year == y).unwrap_or(true)
                && (q.album.is_none() || q.artist.is_none() || lib.artist_tracks.row(q.artist.unwrap()).binary_search(&id).is_ok())
                && (q.genre.is_none()
                    || (q.album.is_none() && q.artist.is_none())
                    || lib.track_genres.row(id).contains(&q.genre.unwrap()))
                && terms.as_ref().map(|tm| tm.matches(lib.s(t.fold))).unwrap_or(true)
        })
        .collect();
    let sort = q.sort.unwrap_or(natural);
    if sort != natural || (sort == TrackSort::AlbumTrack && q.album.is_none()) {
        match sort {
            TrackSort::Title => out.sort_by(|a, b| lib.s(lib.tracks[*a as usize].fold).cmp(lib.s(lib.tracks[*b as usize].fold))),
            TrackSort::AlbumTrack => out.sort_by(|a, b| {
                let (x, y) = (&lib.tracks[*a as usize], &lib.tracks[*b as usize]);
                let ak = |t: &Track| lib.album(t.album).map(|al| (al.year, lib.s(al.sort))).unwrap_or((0, ""));
                ak(x).cmp(&ak(y)).then(x.album.cmp(&y.album)).then((x.disc, x.track_no).cmp(&(y.disc, y.track_no)))
            }),
            TrackSort::TrackNum => out.sort_by_key(|a| {
                let t = &lib.tracks[*a as usize];
                (t.disc, t.track_no)
            }),
            TrackSort::Random => fastrand::shuffle(&mut out),
            TrackSort::New => out.sort_by(|a, b| lib.tracks[*b as usize].added.cmp(&lib.tracks[*a as usize].added)),
        }
    }
    out
}

/// Random tracks, optionally constrained to genres/artists ("Don't Stop the
/// Music" / random mix). Avoids `exclude`.
pub fn random_tracks(
    lib: &Library,
    view: Option<&View>,
    n: usize,
    genres_: &[GenreId],
    artists_: &[ArtistId],
    exclude: &[TrackId],
) -> Vec<TrackId> {
    let mut pool: Vec<TrackId> = if !artists_.is_empty() || !genres_.is_empty() {
        let mut v: Vec<u32> = artists_
            .iter()
            .flat_map(|a| lib.artist_tracks.row(*a).iter().copied())
            .chain(genres_.iter().flat_map(|g| lib.genre_tracks.row(*g).iter().copied()))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    } else {
        Vec::new()
    };
    let ok = |id: TrackId| lib.track(id).is_some() && vis(view, |v| v.tracks.get(id)) && !exclude.contains(&id);
    pool.retain(|t| ok(*t));
    if pool.len() < n {
        // Widen to the whole library.
        let total = lib.tracks.len() as u32;
        let mut tries = 0;
        while pool.len() < n && tries < n * 50 && total > 0 {
            let id = fastrand::u32(0..total);
            if ok(id) && !pool.contains(&id) {
                pool.push(id);
            }
            tries += 1;
        }
    }
    fastrand::shuffle(&mut pool);
    pool.truncate(n);
    pool
}

#[cfg(test)]
mod tests {
    use super::super::build::{RawTrack, build};
    use super::*;

    #[test]
    fn queries_and_views() {
        let mk = |p: &str, t: &str, a: &str, al: &str, g: &str, y: u16, ex: Option<bool>| RawTrack {
            path: PathBuf::from(p),
            title: t.into(),
            artists: vec![a.into()],
            album: al.into(),
            genres: vec![g.into()],
            year: y,
            explicit: ex,
            ..Default::default()
        };
        let lib = build(
            &[PathBuf::from("/m")],
            vec![
                mk("/m/a/1.flac", "Hello World", "Alpha", "First", "Rock", 1990, None),
                mk("/m/a/2.flac", "Goodbye", "Alpha", "First", "Rock", 1990, Some(true)),
                mk("/m/b/1.flac", "Héllo Again", "Beta", "Second", "Jazz", 2000, None),
            ],
            None,
        );
        let hits = tracks(&lib, None, &TrackQuery { search: Some("hello"), ..Default::default() });
        assert_eq!(hits.len(), 2);
        let view = View::build(&lib, |_, t| !t.explicit());
        assert_eq!(view.tracks.count(), 2);
        let all = tracks(&lib, Some(&view), &TrackQuery::default());
        assert!(all.iter().all(|t| !lib.tracks[*t as usize].explicit()));
        assert_eq!(years(&lib, None), vec![2000, 1990]);
        let jazz = genres(&lib, None, Some("jaz"));
        assert_eq!(jazz.len(), 1);
        let al = albums(&lib, None, &AlbumQuery { genre: Some(jazz[0]), ..Default::default() });
        assert_eq!(lib.s(lib.albums[al[0] as usize].title), "Second");
        let ar = artists(&lib, None, &ArtistQuery::default());
        assert_eq!(ar.len(), 2);
    }
}
