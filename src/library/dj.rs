//! The manually chosen songs anchor a queue. Recent plays smooth the
//! transition, but an endless chain of suggestions cannot move the anchor.
use super::query::Where;
use super::*;
use crate::library::query::View;
use rusqlite::types::Value;
use std::collections::{HashMap, HashSet};

/// A long track alone could just be a mix. Require a book marker too.
/// Shared with Medic. All callers use the tracks alias t.
pub(crate) const LIKELY_BOOK: &str = "(t.duration_ms>=3600000 AND
    (lower(t.file) LIKE '%book %' OR lower(t.file) LIKE '%audiobook%'
     OR lower(t.title) LIKE '%audiobook%' OR lower(t.file) LIKE '%.m4b'))";

const FIELDS: [&str; 9] = [
    "energy",
    "aggressive",
    "relaxed",
    "acoustic",
    "electronic",
    "danceable",
    "instrumental",
    "happy",
    "sad",
];
const WEIGHT: [f64; 9] = [3., 2., 1., 1.5, 1., 0.8, 0.7, 0.4, 0.4];

#[derive(Clone, Copy, Default)]
struct Profile([Option<f64>; 9]);
impl Profile {
    fn read(row: &rusqlite::Row<'_>, off: usize) -> Self {
        Self(std::array::from_fn(|i| {
            row.get::<_, Option<f64>>(off + i)
                .ok()
                .flatten()
                .filter(|v| (0.0..=1.0).contains(v))
        }))
    }
    fn distance(&self, other: &Self) -> Option<f64> {
        let mut total = 0.;
        let mut weight = 0.;
        for (i, w) in WEIGHT.iter().enumerate() {
            if let (Some(a), Some(b)) = (self.0[i], other.0[i]) {
                total += w * (a - b).abs();
                weight += w;
            }
        }
        (weight >= 3.).then(|| total / weight)
    }
    fn score(&self, anchor: &Self, last: &Self, dislikes: &[Self]) -> f64 {
        let Some(a) = self.distance(anchor).or_else(|| self.distance(last)) else {
            return if anchor.0[0].is_some() || last.0[0].is_some() {
                -3.5
            } else {
                0.
            };
        };
        let mut cost = 10. * a + 4. * self.distance(last).unwrap_or(a);
        if let (Some(e), Some(target)) = (self.0[0], anchor.0[0].or(last.0[0])) {
            cost += 12. * ((e - target).abs() - 0.22).max(0.);
        }
        let near = dislikes
            .iter()
            .filter_map(|p| self.distance(p))
            .fold(1., f64::min);
        -cost - 9. * (0.20 - near).max(0.)
    }
}

#[derive(Default)]
pub struct Seeds<'a> {
    pub manual: &'a [TrackId],
    pub recent: &'a [TrackId],
    pub rejected: &'a [TrackId],
    pub exclude: &'a [TrackId],
    pub clean: bool,
    /// The listener's corrections: genres to lean towards or keep out, and
    /// calmer (negative) or livelier (positive) energy, -2 to 2.
    pub prefer: &'a [GenreId],
    pub avoid: &'a [GenreId],
    pub energy: i8,
    /// Artists similar to the anchors', each 0 to 1 (see `similar::ready`).
    pub similar: &'a [(ArtistId, f32)],
}

/// What steers the DJ right now, for the steering panel.
#[derive(serde::Serialize)]
pub struct Explain {
    /// The sound it aims for (0 to 1 each), from the anchors' analysis.
    pub target: Vec<(&'static str, f64)>,
    /// Energy before the listener's nudge.
    pub energy: Option<f64>,
    pub genres: Vec<(GenreId, String)>,
    pub year: u16,
    /// Artists just played, held back for variety.
    pub held_artists: Vec<String>,
}

/// What a song by the most similar artist gains: a little more than a shared genre.
const SIMILAR: f64 = 2.0;

/// Energy moves this far per step of the listener's nudge.
const NUDGE: f64 = 0.15;

impl Seeds<'_> {
    fn anchor(&self) -> &[TrackId] {
        if self.manual.is_empty() { self.recent } else { self.manual }
    }
}

impl Library {
    /// The sound the anchors share, the first (latest) counting three times.
    fn anchor_profile(&self, anchor: &[TrackId]) -> Profile {
        let cols = FIELDS.map(|n| format!("a.{n}")).join(",");
        self.db.read(|db| {
            let mut profiles = db.prepare(&format!("SELECT {cols} FROM track_analysis a WHERE track_id=?"))?;
            let mut target = Profile::default();
            let mut weights = [0.; 9];
            for (i, p) in anchor.iter().filter_map(|id| profiles.query_row([id], |r| Ok(Profile::read(r, 0))).ok()).enumerate() {
                let weight = if i == 0 { 3.0 } else { 1.0 };
                for (j, slot) in target.0.iter_mut().enumerate() {
                    if let Some(val) = p.0[j] {
                        *slot.get_or_insert(0.) += val * weight;
                        weights[j] += weight;
                    }
                }
            }
            for (v, w) in target.0.iter_mut().zip(weights) {
                if let Some(x) = v { *x /= w; }
            }
            Ok(target)
        }).unwrap_or_default()
    }

    fn nudged(&self, seeds: &Seeds<'_>) -> Profile {
        let mut target = self.anchor_profile(seeds.anchor());
        if let Some(e) = target.0[0].as_mut() {
            *e = (*e + NUDGE * f64::from(seeds.energy.clamp(-2, 2))).clamp(0., 1.);
        }
        target
    }

    /// The anchors' genres, with the listener's preferred ones and without
    /// the ones they keep out.
    fn steer_genres(seeds: &Seeds<'_>, anchors: &[TrackInfo]) -> Vec<(GenreId, String)> {
        let mut seen = HashSet::new();
        anchors.iter().flat_map(|t| t.genres.iter().cloned())
            .filter(|(g, _)| !seeds.avoid.contains(g) && seen.insert(*g))
            .collect()
    }

    pub fn dj_explain(&self, seeds: &Seeds<'_>) -> Explain {
        let anchors = self.tracks_info(seeds.anchor());
        let raw = self.anchor_profile(seeds.anchor());
        let target = self.nudged(seeds);
        let mut held = Vec::new();
        for t in self.tracks_info(seeds.recent) {
            for (_, name) in t.artists {
                if !held.contains(&name) { held.push(name); }
            }
        }
        Explain {
            target: FIELDS.iter().zip(target.0).filter_map(|(n, v)| Some((*n, v?))).collect(),
            energy: raw.0[0],
            genres: Self::steer_genres(seeds, &anchors),
            year: anchors.first().map_or(0, |t| t.year),
            held_artists: held,
        }
    }

    /// Up to `count` songs, each by a different artist.
    pub fn dj_tracks(&self, views: &[&View], seeds: Seeds<'_>, count: usize) -> Vec<TrackId> {
        let ids = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let mut w = Where::default();
        // Stay in the library the music came from: classical leads to
        // classical, music to music.
        let kind = seeds.manual.first().or(seeds.recent.first())
            .and_then(|id| self.tracks_info(&[*id]).into_iter().next()).map_or(Kind::Music, |t| t.kind);
        w.and(&format!("t.kind={} AND NOT {LIKELY_BOOK}", kind as i64), []);
        if seeds.clean {
            w.and("(t.flags & ?) = 0", [Value::from(flags::EXPLICIT)]);
        }
        for v in [seeds.exclude, seeds.rejected] {
            if !v.is_empty() {
                w.and(&format!("t.id NOT IN ({})", ids(v)), []);
            }
        }
        if !seeds.avoid.is_empty() {
            w.and(&format!("NOT EXISTS(SELECT 1 FROM track_genres g WHERE g.track_id=t.id AND g.genre_id IN ({}))", ids(seeds.avoid)), []);
        }
        for view in views {
            w.view(Some(view), "t.id", "t");
        }
        let artists = self
            .tracks_info(seeds.recent)
            .into_iter()
            .flat_map(|t| t.artists.into_iter().map(|x| x.0))
            .collect::<HashSet<_>>();
        let anchors = self.tracks_info(seeds.anchor());
        let mut genres = Self::steer_genres(&seeds, &anchors).into_iter().map(|g| g.0).collect::<Vec<_>>();
        for g in seeds.prefer {
            if !genres.contains(g) { genres.push(*g); }
        }
        let year = anchors.first().map_or(0, |t| t.year);
        let cols = FIELDS.map(|n| format!("a.{n}")).join(",");
        let related = if genres.is_empty() {
            "0".to_owned()
        } else {
            format!(
                "EXISTS(SELECT 1 FROM track_genres g WHERE g.track_id=t.id AND g.genre_id IN ({}))",
                ids(&genres)
            )
        };
        // Preferred genres count for more than the anchors' own.
        let preferred = if seeds.prefer.is_empty() {
            "0".to_owned()
        } else {
            format!("EXISTS(SELECT 1 FROM track_genres g WHERE g.track_id=t.id AND g.genre_id IN ({}))", ids(seeds.prefer))
        };
        let target = self.nudged(&seeds);
        let similar: HashMap<ArtistId, f64> = seeds.similar.iter().map(|(id, s)| (*id, f64::from(*s))).collect();
        let mut candidates=self.db.read(|db|{
            let mut profiles=db.prepare(&format!("SELECT {cols} FROM track_analysis a WHERE track_id=?"))?;
            let mut read=|id:&u32|profiles.query_row([id],|r|Ok(Profile::read(r,0))).ok();
            let last=seeds.recent.first().and_then(&mut read).unwrap_or_default();
            let dislikes=seeds.rejected.iter().rev().take(5).filter_map(&mut read).collect::<Vec<_>>();
            // Bound work on the playback thread. Include a random sample of the
            // whole collection as well as same-genre tracks, regardless of year.
            let any=format!("({} OR (SELECT count(*) FROM tracks)<1500 OR abs(random() % 25)=0)",if genres.is_empty(){"1"}else{&related});
            // Songs by similar artists get places of their own, or a big genre would crowd them out.
            let by_similar=format!("t.id IN (SELECT track_id FROM track_artists WHERE role=0 AND artist_id IN ({}))",ids(&seeds.similar.iter().map(|s|s.0).collect::<Vec<_>>()));
            let sql=|pool:&str,limit:u32|format!("SELECT t.id,coalesce((SELECT artist_id FROM track_artists ta WHERE ta.track_id=t.id AND ta.role=0 ORDER BY pos LIMIT 1), al.artist_id,0),
            t.year,{related},{cols},{preferred} FROM tracks t LEFT JOIN albums al ON al.id=t.album_id LEFT JOIN track_analysis a ON a.track_id=t.id WHERE 1{} AND {pool} ORDER BY random() LIMIT {limit}",w.sql);
            let mut score=|r:&rusqlite::Row<'_>|{
                let artist=r.get::<_,u32>(1)?;
                let mut score=Profile::read(r,4).score(&target,&last,&dislikes);
                if r.get::<_,bool>(3)?{score+=1.7;}
                if r.get::<_,bool>(13)?{score+=1.5;}
                if year!=0 && r.get::<_,u16>(2)?.abs_diff(year)<=7{score+=0.3;}
                if artists.contains(&artist){score-=1.8;}
                score+=SIMILAR*similar.get(&artist).copied().unwrap_or(0.);
                Ok((r.get::<_,u32>(0)?,artist,score+fastrand::f64()*0.65))
            };
            let mut found=db.prepare(&sql(&any,900))?.query_map(rusqlite::params_from_iter(w.vals.iter()),&mut score)?.collect::<DbResult<Vec<_>>>()?;
            if !similar.is_empty(){
                let have=found.iter().map(|x|x.0).collect::<HashSet<_>>();
                let more=db.prepare(&sql(&by_similar,300))?.query_map(rusqlite::params_from_iter(w.vals.iter()),&mut score)?.collect::<DbResult<Vec<_>>>()?;
                found.extend(more.into_iter().filter(|x|!have.contains(&x.0)));
            }
            Ok(found)
        }).unwrap_or_else(|e|{tracing::error!("Choosing DJ tracks: {e}");vec![]});
        candidates.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));
        let mut picked = HashSet::new();
        candidates
            .into_iter()
            .filter(|(_, a, _)| *a == 0 || picked.insert(*a))
            .take(count)
            .map(|x| x.0)
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_respects_views_rejections_and_explicit_filter() {
        use crate::library::{
            analysis::Analysis,
            scan::{self, RawTrack},
        };
        let root = std::env::temp_dir().join(format!("trill-dj-{}", fastrand::u64(..)));
        std::fs::create_dir(&root).unwrap();
        let l = Library::open(&root.join("trill.db")).unwrap();
        let mut songs = (0..7)
            .map(|i| RawTrack {
                path: root.join(format!("{i}.mp3")),
                title: format!("Track {i}"),
                artists: vec![format!("Artist {i}")],
                genres: vec!["Folk".into()],
                explicit: Some(i == 3),
                analysis: {
                    let mut a = Analysis::default();
                    a.energy = Some(if i == 5 { 0.99 } else { 0.1 });
                    a
                },
                ..Default::default()
            })
            .collect::<Vec<_>>();
        songs[6].path = root.join("Novel Book 3.mp3");
        songs[6].duration_ms = 36_300_000;
        l.db.write(|c| scan::apply(c, &[(root.clone(), Kind::Music)], songs.clone(), &[]))
            .unwrap();
        let ids = songs
            .iter()
            .map(|s| l.find_track_by_path(&s.path).unwrap())
            .collect::<Vec<_>>();
        for i in [1, 2, 3, 5, 6] {
            l.db.write(|c| c.execute("INSERT INTO allowed VALUES('test','t',?)", [ids[i]]))
                .unwrap();
        }
        let v = View {
            profile: "test".into(),
            tracks: Default::default(),
            generation: 0,
        };
        let r = l.dj_tracks(
            &[&v],
            Seeds {
                manual: &ids[..1],
                recent: &ids[..1],
                rejected: &ids[1..2],
                exclude: &ids[..1],
                clean: true,
                ..Default::default()
            },
            3,
        );
        assert_eq!(r, vec![ids[2], ids[5]]);
        // A similar artist outweighs a better match in energy, but not the rules.
        let artist = |i: usize| l.tracks_info(&ids[i..=i])[0].artists[0].0;
        for i in 0..5 {
            l.db.write(|c| c.execute("UPDATE track_analysis SET energy = ? WHERE track_id = ?", rusqlite::params![if i == 4 { 0.2 } else { 0.1 }, ids[i]])).unwrap();
        }
        let similar = [(artist(4), 1.0), (artist(3), 1.0), (artist(1), 1.0)];
        let r = l.dj_tracks(&[], Seeds { manual: &ids[..1], recent: &ids[..1], rejected: &ids[1..2], exclude: &ids[..1], clean: true, similar: &similar, ..Default::default() }, 3);
        assert_eq!(r[0], ids[4]);
        assert!(!r.contains(&ids[3]) && !r.contains(&ids[1]));
        // Keeping the anchors' genre out leaves nothing here.
        let folk = l.tracks_info(&ids[..1])[0].genres[0].0;
        let none = l.dj_tracks(&[&v], Seeds { manual: &ids[..1], recent: &ids[..1], avoid: &[folk], ..Default::default() }, 3);
        assert!(none.is_empty());
        assert!(l.dj_explain(&Seeds { manual: &ids[..1], avoid: &[folk], ..Default::default() }).genres.is_empty());
        drop(l);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn manual_seed_beats_an_unwanted_pivot() {
        let folk = Profile([Some(0.1); 9]);
        let metal = Profile([Some(0.95); 9]);
        assert!(folk.score(&folk, &metal, &[]) > metal.score(&folk, &metal, &[]) + 2.);
        assert!(folk.score(&folk, &folk, &[folk]) < folk.score(&folk, &folk, &[]));
    }
}
