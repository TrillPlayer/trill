//! The manually chosen songs anchor a queue. Recent plays smooth the
//! transition, but an endless chain of suggestions cannot move the anchor.
use super::query::Where;
use super::*;
use crate::library::query::View;
use rusqlite::types::Value;
use std::collections::HashSet;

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

pub struct Seeds<'a> {
    pub manual: &'a [TrackId],
    pub recent: &'a [TrackId],
    pub rejected: &'a [TrackId],
    pub exclude: &'a [TrackId],
    pub clean: bool,
}
impl Library {
    pub fn dj_tracks(&self, views: &[&View], seeds: Seeds<'_>) -> Vec<TrackId> {
        let ids = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let mut w = Where::default();
        w.and(&format!("t.kind=0 AND NOT {LIKELY_BOOK}"), []);
        if seeds.clean {
            w.and("(t.flags & ?) = 0", [Value::from(flags::EXPLICIT)]);
        }
        for v in [seeds.exclude, seeds.rejected] {
            if !v.is_empty() {
                w.and(&format!("t.id NOT IN ({})", ids(v)), []);
            }
        }
        for view in views {
            w.view(Some(view), "t.id", "t");
        }
        let anchor = if seeds.manual.is_empty() {
            seeds.recent
        } else {
            seeds.manual
        };
        let artists = self
            .tracks_info(seeds.recent)
            .into_iter()
            .flat_map(|t| t.artists.into_iter().map(|x| x.0))
            .collect::<HashSet<_>>();
        let anchors = self.tracks_info(anchor);
        let genres = anchors
            .iter()
            .flat_map(|t| t.genres.iter().map(|g| g.0))
            .collect::<Vec<_>>();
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
        let mut candidates=self.db.read(|db|{
            let mut profiles=db.prepare(&format!("SELECT {cols} FROM track_analysis a WHERE track_id=?"))?;
            let mut read=|id:&u32|profiles.query_row([id],|r|Ok(Profile::read(r,0))).ok();
            let mut target=Profile::default();
            let mut weights=[0.;9];
            for (i,p) in anchor.iter().filter_map(&mut read).enumerate(){
                let weight=if i==0 {3.0}else{1.0};
                for (j,slot) in target.0.iter_mut().enumerate(){
                    if let Some(val)=p.0[j]{*slot.get_or_insert(0.)+=val*weight;weights[j]+=weight;}
                }
            }
            for (v,w) in target.0.iter_mut().zip(weights){if let Some(x)=v{*x/=w;}}
            let last=seeds.recent.first().and_then(&mut read).unwrap_or_default();
            let dislikes=seeds.rejected.iter().rev().take(5).filter_map(&mut read).collect::<Vec<_>>();
            // Bound work on the playback thread. Include a random sample of the
            // whole collection as well as same-genre tracks, regardless of year.
            let sql=format!("SELECT t.id,coalesce((SELECT artist_id FROM track_artists ta WHERE ta.track_id=t.id AND ta.role=0 ORDER BY pos LIMIT 1), al.artist_id,0),
            t.year,{related},{cols} FROM tracks t LEFT JOIN albums al ON al.id=t.album_id LEFT JOIN track_analysis a ON a.track_id=t.id WHERE 1{} AND ({} OR (SELECT count(*) FROM tracks)<1500 OR abs(random() % 25)=0) ORDER BY random() LIMIT 900",w.sql,if genres.is_empty(){"1"}else{&related});
            let mut q=db.prepare(&sql)?;
            q.query_map(rusqlite::params_from_iter(w.vals.iter()),|r|{
                let artist=r.get::<_,u32>(1)?;
                let mut score=Profile::read(r,4).score(&target,&last,&dislikes);
                if r.get::<_,bool>(3)?{score+=1.7;}
                if year!=0 && r.get::<_,u16>(2)?.abs_diff(year)<=7{score+=0.3;}
                if artists.contains(&artist){score-=1.8;}
                Ok((r.get::<_,u32>(0)?,artist,score+fastrand::f64()*0.65))
            })?.collect::<DbResult<Vec<_>>>()
        }).unwrap_or_else(|e|{tracing::error!("Choosing DJ tracks: {e}");vec![]});
        candidates.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));
        let mut picked = HashSet::new();
        candidates
            .into_iter()
            .filter(|(_, a, _)| *a == 0 || picked.insert(*a))
            .take(3)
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
            },
        );
        assert_eq!(r, vec![ids[2], ids[5]]);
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
