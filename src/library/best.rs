//! "Best of" mixes: what one is made from, and the ones to offer while
//! someone types "best of" and part of an artist, a genre or a decade.

use super::query::{View, Where};
use super::*;
use rusqlite::types::Value;
use std::cmp::Reverse;

/// What a mix is made from: any of these together (an artist's 1980s).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Best {
    pub artist: Option<u32>,
    pub genre: Option<GenreId>,
    /// First and last year, inclusive.
    pub years: Option<(u16, u16)>,
}

impl Best {
    /// Conditions on `tracks t LEFT JOIN albums al`, each starting " AND ".
    pub fn sql(&self) -> (String, Vec<Value>) {
        let w = self.filter();
        (w.sql, w.vals)
    }

    pub(super) fn filter(&self) -> Where {
        let mut w = Where::default();
        // A year means Music alone, as on the Years page. An artist or genre
        // also covers Classical.
        w.and(if self.artist.is_some() || self.genre.is_some() { "t.kind IN (0, 2)" } else { "t.kind = 0" }, []);
        if let Some(artist) = self.artist {
            w.and("t.id IN (SELECT track_id FROM track_artists WHERE artist_id = ? AND role = 0)", [Value::from(artist)]);
        }
        if let Some(genre) = self.genre {
            w.and("t.id IN (SELECT track_id FROM track_genres WHERE genre_id = ?)", [Value::from(genre)]);
        }
        if let Some((first, last)) = self.years {
            w.and("COALESCE(NULLIF(t.year, 0), al.year) BETWEEN ? AND ?", [Value::from(first), Value::from(last)]);
        }
        w
    }
}

/// A mix to offer. `name` follows "Best of": "1990s Rock".
#[derive(Debug, PartialEq)]
pub struct Suggestion {
    pub name: String,
    pub best: Best,
    pub songs: u32,
}

/// An artist or genre: id, name, songs, and plays when asked for.
struct Named {
    id: u32,
    name: String,
    fold: String,
    songs: u32,
    plays: u32,
}

/// Fewest songs worth a mix; fewer do once a period narrows it.
const ENOUGH: u32 = 5;
const ENOUGH_IN_PERIOD: u32 = 3;
const SHOWN: usize = 6;

fn period_name((first, last): (u16, u16)) -> String {
    if first == last { first.to_string() } else { format!("{first}s") }
}

/// The words after "best of", or None when the search doesn't start with it.
fn after_best_of(folded: &str) -> Option<&str> {
    let rest = folded.strip_prefix("the ").unwrap_or(folded).strip_prefix("best of")?;
    if rest.is_empty() { Some(rest) } else { rest.strip_prefix(' ') }
}

/// The periods a word may mean, out of the years with songs. A whole word
/// ("90s", "1990s", "nineties", "1994") stands anywhere; `partial` also takes
/// the start of one still being typed ("9", "199").
fn periods(word: &str, years: &[(u16, u32)], partial: bool) -> Vec<(u16, u16)> {
    let mut decades: Vec<u16> = years.iter().map(|y| y.0 / 10 * 10).collect();
    decades.sort_unstable_by_key(|d| Reverse(*d));
    decades.dedup();
    let spelled = [("fifties", 50), ("sixties", 60), ("seventies", 70), ("eighties", 80), ("nineties", 90), ("noughties", 0)];
    let spelled = spelled.iter().find(|s| s.0 == word).map(|s| format!("{:02}s", s.1));
    let word = spelled.as_deref().unwrap_or(word);
    let digits = word.strip_suffix('s').unwrap_or(word);
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) { return Vec::new(); }
    let whole = digits.len() < word.len();
    let mut found = Vec::new();
    if !whole && digits.len() == 4 {
        found.extend(years.iter().filter(|y| y.0.to_string() == digits).map(|y| (y.0, y.0)));
    } else if !whole && !partial {
        return found;
    }
    found.extend(decades.into_iter().filter(|d| {
        let (short, long) = (format!("{:02}", d % 100), d.to_string());
        if whole { digits == short || digits == long }
        else if digits.len() == 4 { long[..3] == digits[..3] }
        else { short.starts_with(digits) || long.starts_with(digits) }
    }).map(|d| (d, d + 9)));
    found
}

/// How well a name fits what was typed: 0 is the whole name, 1 its start and
/// 2 the start of a later word. "The" at the front counts for nothing, and
/// "u.s. girls" and "us girls" are the same.
fn fit(folded: &str, name: &str, typed: &str) -> Option<u8> {
    let typed = [typed.to_string(), joined(typed)];
    [folded.to_string(), joined(name)].iter().flat_map(|n| typed.iter().filter_map(move |t| fit_as_written(n, t))).min()
}

fn fit_as_written(name: &str, typed: &str) -> Option<u8> {
    let bare = |s: &'_ str| s.strip_prefix("the ").unwrap_or(s).to_string();
    let (name, typed) = (bare(name), bare(typed));
    if name == typed { Some(0) }
    else if name.starts_with(&typed) { Some(1) }
    else if name.contains(&format!(" {typed}")) { Some(2) }
    else { None }
}

fn matching(all: Vec<Named>, typed: &str, enough: u32) -> Vec<(u8, Named)> {
    let mut found: Vec<_> = all.into_iter().filter(|n| n.songs >= enough).filter_map(|n| Some((fit(&n.fold, &n.name, typed)?, n))).collect();
    found.sort_by_key(|(fit, n)| (*fit, Reverse(n.songs)));
    found.truncate(SHOWN);
    found
}

impl Library {
    /// Mixes to offer for a search. After "best of" that's whatever the rest
    /// could become; any other search only gets a mix it names in full.
    pub fn best_suggestions(&self, view: Option<&View>, search: &str) -> DbResult<Vec<Suggestion>> {
        let folded = fold(search);
        let asked = after_best_of(&folded);
        let typed = asked.unwrap_or(&folded).trim();
        if typed.is_empty() && asked.is_none() { return Ok(Vec::new()); }
        let years = self.best_years(view, Best::default())?;
        let mut out = Vec::new();
        let artist = |n: Named, years: Option<(u16, u16)>| Suggestion {
            name: match years { Some(y) => format!("{}, {}", n.name, period_name(y)), None => n.name },
            best: Best { artist: Some(n.id), years, ..Default::default() }, songs: n.songs,
        };
        let genre = |n: Named, years: Option<(u16, u16)>| Suggestion {
            name: match years { Some(y) => format!("{} {}", period_name(y), n.name), None => n.name },
            best: Best { genre: Some(n.id), years, ..Default::default() }, songs: n.songs,
        };
        let period = |y: (u16, u16)| Suggestion {
            name: period_name(y), best: Best { years: Some(y), ..Default::default() },
            songs: years.iter().filter(|(year, _)| (y.0..=y.1).contains(year)).map(|y| y.1).sum(),
        };

        if typed.is_empty() {
            out.extend(periods("1", &years, true).into_iter().chain(periods("2", &years, true)).collect::<std::collections::BTreeSet<_>>().into_iter().rev().map(period));
            let mut genres = self.best_genres(view, None)?;
            genres.sort_by_key(|g| Reverse(g.songs));
            out.extend(genres.into_iter().take(SHOWN).map(|g| genre(g, None)));
            let mut artists = self.best_artists(view, None, true)?;
            artists.retain(|a| a.songs >= ENOUGH);
            artists.sort_by_key(|a| Reverse((a.plays, a.songs)));
            out.extend(artists.into_iter().take(SHOWN).map(|a| artist(a, None)));
            return Ok(out);
        }

        // Read as a name first: The 1975 and 10cc are artists.
        let mut genres = matching(self.best_genres(view, None)?, typed, ENOUGH);
        let mut artists = matching(self.best_artists(view, None, false)?, typed, ENOUGH);
        let words: Vec<&str> = typed.split(' ').filter(|w| !matches!(*w, "the" | "from" | "in")).collect();
        if asked.is_none() {
            genres.retain(|g| g.0 == 0);
            artists.retain(|a| a.0 == 0);
            if let [word] = words[..] { out.extend(periods(word, &years, false).into_iter().take(1).map(period)); }
            out.extend(artists.into_iter().map(|a| artist(a.1, None)));
            out.extend(genres.into_iter().map(|g| genre(g.1, None)));
            return Ok(out);
        }
        // Then as a period, alone or with a name before or after it.
        let dated = words.iter().enumerate().find_map(|(i, word)| {
            let found = periods(word, &years, i + 1 == words.len());
            (!found.is_empty()).then_some((i, found))
        });
        let (whole, part): (Vec<_>, Vec<_>) = artists.into_iter().partition(|a| a.0 == 0);
        out.extend(whole.into_iter().map(|a| artist(a.1, None)));
        if let Some((at, found)) = dated {
            let rest = words.iter().enumerate().filter(|(i, _)| *i != at).map(|(_, w)| *w).collect::<Vec<_>>().join(" ");
            if rest.is_empty() {
                let only = found[0];
                let single = found.len() == 1;
                out.extend(found.into_iter().map(period));
                if single {
                    let mut within = self.best_genres(view, Some(only))?;
                    within.retain(|g| g.songs >= ENOUGH);
                    within.sort_by_key(|g| Reverse(g.songs));
                    out.extend(within.into_iter().take(SHOWN).map(|g| genre(g, Some(only))));
                }
            } else {
                for years in found.into_iter().take(3) {
                    out.extend(matching(self.best_genres(view, Some(years))?, &rest, ENOUGH_IN_PERIOD).into_iter().map(|g| genre(g.1, Some(years))));
                    out.extend(matching(self.best_artists(view, Some(years), false)?, &rest, ENOUGH_IN_PERIOD).into_iter().map(|a| artist(a.1, Some(years))));
                }
            }
        }
        let exact = genres.first().filter(|g| g.0 == 0).map(|g| (g.1.id, g.1.name.clone()));
        out.extend(genres.into_iter().map(|g| genre(g.1, None)));
        out.extend(part.into_iter().map(|a| artist(a.1, None)));
        // A genre typed in full goes on to its decades.
        if let Some((id, name)) = exact {
            let mut decades = std::collections::BTreeMap::<u16, u32>::new();
            for (year, songs) in self.best_years(view, Best { genre: Some(id), ..Default::default() })? { *decades.entry(year / 10 * 10).or_default() += songs; }
            out.extend(decades.into_iter().rev().filter(|d| d.1 >= ENOUGH).map(|(decade, songs)| {
                genre(Named { id, name: name.clone(), fold: String::new(), songs, plays: 0 }, Some((decade, decade + 9)))
            }));
        }
        // Nothing starts like that: forgive a slip, as the search below does.
        if out.is_empty() {
            let near = self.artists(view, &query::ArtistQuery { kind: Some(Kind::Music), search: Some(typed), ..Default::default() }, 0, 50).1;
            let mut all = self.best_artists(view, None, false)?;
            all.retain(|a| a.songs >= ENOUGH && near.iter().any(|n| n.id == a.id));
            all.sort_by_key(|a| Reverse(a.songs));
            out.extend(all.into_iter().take(SHOWN).map(|a| artist(a, None)));
        }
        Ok(out)
    }

    /// Songs in each year.
    fn best_years(&self, view: Option<&View>, best: Best) -> DbResult<Vec<(u16, u32)>> {
        let mut w = best.filter();
        w.view(view, "t.id", "t");
        self.db.read(|c| {
            let mut st = c.prepare(&format!(
                "SELECT COALESCE(NULLIF(t.year, 0), al.year) AS y, COUNT(*) FROM tracks t LEFT JOIN albums al ON al.id = t.album_id
                 WHERE 1{} AND y BETWEEN 1000 AND 9999 GROUP BY y ORDER BY y DESC", w.sql))?;
            st.query_map(rusqlite::params_from_iter(w.vals.iter()), |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        })
    }

    fn best_genres(&self, view: Option<&View>, years: Option<(u16, u16)>) -> DbResult<Vec<Named>> {
        self.best_named(view, years, "genres n JOIN track_genres x ON x.genre_id = n.id", "", false)
    }

    fn best_artists(&self, view: Option<&View>, years: Option<(u16, u16)>, plays: bool) -> DbResult<Vec<Named>> {
        self.best_named(view, years, "artists n JOIN track_artists x ON x.artist_id = n.id AND x.role = 0",
            " AND n.fold NOT IN ('', 'various artists', 'various', 'unknown artist')", plays)
    }

    fn best_named(&self, view: Option<&View>, years: Option<(u16, u16)>, from: &str, and: &str, plays: bool) -> DbResult<Vec<Named>> {
        let mut w = Where::default();
        w.and("t.kind IN (0, 2)", []);
        if let Some((first, last)) = years {
            w.and("COALESCE(NULLIF(t.year, 0), al.year) BETWEEN ? AND ?", [Value::from(first), Value::from(last)]);
        }
        w.view(view, "t.id", "t");
        let (sum, join) = if plays {
            ("COALESCE(SUM(s.plays), 0)", "JOIN dirs d ON d.id = t.dir_id LEFT JOIN stats s ON s.path = (d.path || '/' || t.file)")
        } else { ("0", "") };
        self.db.read(|c| {
            let mut st = c.prepare(&format!(
                "SELECT n.id, n.name, n.fold, COUNT(*), {sum} FROM {from} JOIN tracks t ON t.id = x.track_id
                 LEFT JOIN albums al ON al.id = t.album_id {join} WHERE 1{}{and} GROUP BY n.id", w.sql))?;
            st.query_map(rusqlite::params_from_iter(w.vals.iter()), |r| {
                Ok(Named { id: r.get(0)?, name: r.get(1)?, fold: r.get(2)?, songs: r.get(3)?, plays: r.get(4)? })
            })?.collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::scan::{RawTrack, apply};

    #[test]
    fn periods_from_what_is_typed() {
        let years = [(2021, 1), (2004, 1), (1994, 1), (1990, 1), (1975, 1), (1920, 1)];
        let whole = |w| periods(w, &years, false);
        assert_eq!(whole("90s"), [(1990, 1999)]);
        assert_eq!(whole("nineties"), [(1990, 1999)]);
        assert_eq!(whole("1990s"), [(1990, 1999)]);
        assert_eq!(whole("20s"), [(2020, 2029), (1920, 1929)]);
        assert_eq!(whole("1994"), [(1994, 1994), (1990, 1999)]);
        assert_eq!(whole("9"), []);
        assert_eq!(whole("80s"), [], "nothing from then");
        assert_eq!(whole("s"), []);
        assert_eq!(periods("9", &years, true), [(1990, 1999)]);
        assert_eq!(periods("199", &years, true), [(1990, 1999)]);
        assert_eq!(after_best_of("best of"), Some(""));
        assert_eq!(after_best_of("the best of queen"), Some("queen"));
        assert_eq!(after_best_of("best offer"), None);
    }

    #[test]
    fn suggestions_complete_artists_genres_and_decades() {
        let dir = std::env::temp_dir().join(format!("trill-best-{}", crate::security::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(&dir.join("lib.db")).unwrap();
        let mut tracks = Vec::new();
        for (artist, genre, year, songs) in [("Queen", "Rock", 1984, 30), ("Queen", "Rock", 1991, 6), ("Queens of the Stone Age", "Rock", 2002, 8),
            ("The 1975", "Pop", 2016, 9), ("One Song", "Pop", 1994, 1), ("U.S. Girls", "", 0, 7)] {
            tracks.extend((0..songs).map(|n| RawTrack {
                kind: Some(Kind::Music), path: format!("/music/{artist}-{year}-{n}.mp3").into(), title: format!("Song {year} {n}"), album: format!("{artist} {year}"),
                artists: vec![artist.into()], album_artists: vec![artist.into()], genres: vec![genre.into()], year, ..Default::default()
            }));
        }
        lib.db.write(|c| apply(c, &[("/music".into(), Kind::Music)], tracks, &[])).unwrap();
        let names = |q: &str| lib.best_suggestions(None, q).unwrap().into_iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names("best of"), ["2010s", "2000s", "1990s", "1980s", "Rock", "Pop", "Queen", "The 1975", "Queens of the Stone Age", "U.S. Girls"]);
        assert_eq!(names("best of que"), ["Queen", "Queens of the Stone Age"]);
        assert_eq!(names("Best of the 90's"), ["1990s", "1990s Rock"]);
        assert_eq!(names("best of 80s ro"), ["1980s Rock"]);
        assert_eq!(names("best of queen 90s"), ["Queen, 1990s"]);
        assert_eq!(names("best of the 1975")[0], "The 1975");
        assert_eq!(names("best of rock"), ["Rock", "2000s Rock", "1990s Rock", "1980s Rock"]);
        assert_eq!(names("best of quene"), ["Queen"]);
        assert_eq!(names("best of one song"), [""; 0]);
        // Any other search is offered only what it names in full.
        assert_eq!(names("queen"), ["Queen"]);
        assert_eq!(names("90s"), ["1990s"]);
        assert_eq!(names("que"), [""; 0]);
        assert_eq!(names(""), [""; 0]);
        // However it's punctuated.
        for typed in ["u.s. girls", "u.s girls", "us girls", "best of us gir"] { assert_eq!(names(typed), ["U.S. Girls"], "{typed}"); }

        // An artist's mix is their own songs, and not simply all of them.
        let queen = lib.best_suggestions(None, "queen").unwrap().remove(0).best;
        let mix = lib.best_mix(&Default::default(), None, &queen, &Default::default(), false).unwrap();
        assert_eq!(mix.len(), 18);
        let eighties = Best { years: Some((1980, 1989)), ..queen };
        let mix = lib.best_mix(&Default::default(), None, &eighties, &Default::default(), false).unwrap();
        assert!(mix.iter().all(|id| lib.track(*id).unwrap().title.starts_with("Song 1984")));
        let _ = std::fs::remove_dir_all(dir);
    }
}
