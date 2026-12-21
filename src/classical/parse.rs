//! Reading classical structure out of messy tags: which composer a name or
//! title means, and which work and movement a track title names.

use crate::library::fold;
use std::collections::HashMap;
use std::sync::OnceLock;

/// The kind of piece a work's title names, for browsing by form.
pub const FORMS: &[(&str, &[&str])] = &[
    ("Symphonies", &["symphony", "symphonie", "sinfonie", "sinfonia", "symphonies"]),
    ("Concertos", &["concerto", "konzert", "concertos", "concerti", "concierto", "concertino"]),
    ("Sonatas", &["sonata", "sonate", "sonatina", "sonatas"]),
    ("Opera", &["opera", "act", "akt", "aria", "libretto", "operetta"]),
    ("Choral", &["mass", "messe", "requiem", "missa", "magnificat", "gloria", "cantata", "kantate", "oratorio", "motet", "hymn", "chant", "psalm", "psalms", "ave", "stabat", "miserere", "te deum", "vespers", "passion", "anthem", "choir", "chorus"]),
    ("Chamber", &["quartet", "quartett", "quintet", "trio", "duo", "octet", "septet", "sextet", "serenade", "divertimento", "string quartet"]),
    ("Orchestral", &["overture", "ouverture", "tone poem", "symphonic poem", "orchestra", "orchestral", "strings", "intermezzo", "ballet", "fantasia", "fanfare", "romance", "romanze", "adagio for", "poem"]),
    ("Keyboard", &["nocturne", "nocturnes", "prelude", "preludes", "étude", "etude", "etudes", "études", "fugue", "waltz", "waltzes", "valse", "mazurka", "polonaise", "impromptu", "impromptus", "ballade", "ballades", "bagatelle", "bagatelles", "gymnopedie", "gymnopédie", "gymnopedies", "gnossienne", "gnossiennes", "clavier", "klavier", "metamorphosis", "piano", "organ", "invention", "partita", "moments", "variations", "arabesque", "arabesques", "toccata"]),
    ("Dances & suites", &["suite", "suites", "dance", "dances", "march", "marche", "polka", "minuet", "menuet", "gavotte", "bourree", "tarantella", "rhapsody"]),
    ("Songs", &["song", "songs", "lied", "lieder", "cycle"]),
    ("Film", &["soundtrack", "film", "motion picture", "original score"]),
];

/// Album titles that gather separate pieces, never one work.
/// Genres that mark a song as classical, for sorting imports.
const GENRES: &[&str] = &[
    "classical", "classic", "modern classical", "contemporary classical", "classical crossover", "neoclassical", "neo classical",
    "opera", "operetta", "orchestral", "orchestra", "symphony", "symphonic", "minimalism", "post minimalism", "minimal classical",
    "baroque", "early music", "renaissance", "medieval", "classical period", "romantic", "romantic era", "impressionism", "impressionist",
    "chamber music", "chamber", "choral", "choir", "sacred", "chant", "gregorian chant", "art song", "lieder", "lied", "ballet",
    "oratorio", "cantata", "concerto", "sonata", "string quartet", "symphonic music", "avant garde classical", "serialism",
];

/// One song of a release being imported, as its tags have it.
#[derive(Default)]
pub struct ImportSong {
    pub genres: Vec<String>,
    pub composers: Vec<String>,
    pub artists: Vec<String>,
    pub title: String,
}

/// Whether a release being imported belongs in the Classical library: at
/// least half its songs have a classical genre, and Trill knows the composer
/// of at least a third (from a composer tag, the artist, the song title, or
/// an album named after them: "Handel's Messiah", "Bach - Partitas"). A pop
/// album tagged "Opera" has no composer Trill knows, so it stays in Music.
pub fn import_is_classical(album: &str, songs: &[ImportSong]) -> bool {
    if songs.is_empty() {
        return false;
    }
    let n = songs.len();
    let genre = songs.iter().filter(|s| s.genres.iter().any(|g| GENRES.contains(&fold(g).as_str()))).count();
    let album_composer = album.split([':', '-', '(']).next().map(str::trim)
        .map(|front| front.strip_suffix("'s").or_else(|| front.strip_suffix("’s")).unwrap_or(front))
        .and_then(|front| find_composer(front, true))
        .or_else(|| ["'s ", "’s "].iter().find_map(|sep| album.split_once(sep).and_then(|(who, _)| find_composer(who, true))));
    let composer = songs.iter().filter(|s| album_composer.is_some()
        || s.composers.iter().any(|c| find_composer(c, true).is_some())
        || s.artists.iter().any(|a| find_composer(a, false).is_some())
        || composer_in_title(&s.title).is_some()).count();
    genre * 2 >= n && composer * 3 >= n
}

pub fn generic_album(album: &str) -> bool {
    let f = fold(album);
    ["greatest", "best of", "collection", "essential", "favourite", "favorite", "hits", "classics", "classical", "anthology", "selected",
        "beautiful", "relaxing", "music for", "moods", "masterpieces", "most famous", "the very best"]
        .iter().any(|w| f.contains(w))
}

/// The form a work's title names (the first that matches), if any.
pub fn form(title: &str) -> Option<&'static str> {
    let f = fold(title);
    let words: Vec<&str> = f.split(' ').collect();
    FORMS.iter().find(|(_, keys)| keys.iter().any(|k| {
        let k = fold(k);
        if k.contains(' ') { f.contains(&k) } else { words.iter().any(|w| *w == k) }
    })).map(|(name, _)| *name)
}

/// A composer from Trill's built-in list (`composers.txt`).
#[derive(Clone, Debug)]
pub struct Known {
    pub name: &'static str,
    pub short: &'static str,
    pub born: Option<u16>,
    pub died: Option<u16>,
    pub period: &'static str,
    pub nation: &'static str,
}

pub const PERIODS: &[(&str, &str)] = &[
    ("Medieval", "Before 1400"),
    ("Renaissance", "1400 to 1600"),
    ("Baroque", "1600 to 1750"),
    ("Classical", "1750 to 1820"),
    ("Romantic", "1820 to 1900"),
    ("Modern", "1900 to 1975"),
    ("Contemporary", "Since 1975"),
];

struct Composers {
    list: Vec<Known>,
    /// Full names and listed spellings, folded with initials joined.
    full: HashMap<String, usize>,
    /// Surnames that only one composer has (or that one claims).
    surname: HashMap<String, usize>,
}

/// "J. S. Bach" and "JS Bach" both become "js bach".
pub fn name_key(s: &str) -> String {
    let s = match s.split_once(", ") {
        // "Bach, Johann Sebastian"
        Some((last, first)) if !first.trim().is_empty() && !last.contains(' ') && !first.contains(',') => format!("{first} {last}"),
        _ => s.to_string(),
    };
    // Runs of single letters are initials: "j s bach" -> "js bach".
    let mut out: Vec<String> = Vec::new();
    let mut initials = false;
    for w in fold(&s).split(' ').filter(|w| !w.is_empty()) {
        match out.last_mut() {
            Some(prev) if w.len() == 1 && initials => prev.push_str(w),
            _ => {
                initials = w.len() == 1;
                out.push(w.to_string());
            }
        }
    }
    out.join(" ")
}

fn composers() -> &'static Composers {
    static C: OnceLock<Composers> = OnceLock::new();
    C.get_or_init(|| {
        let mut list = Vec::new();
        let mut full = HashMap::new();
        let mut claimed: HashMap<String, usize> = HashMap::new();
        let mut surnames: HashMap<String, Vec<usize>> = HashMap::new();
        for line in include_str!("composers.txt").lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let f: Vec<&'static str> = line.split('|').collect();
            if f.len() != 7 {
                continue;
            }
            let i = list.len();
            list.push(Known { name: f[0], short: f[1], born: f[2].parse().ok(), died: f[3].parse().ok(), period: f[4], nation: f[5] });
            full.insert(name_key(f[0]), i);
            for alt in f[6].split(';').map(str::trim).filter(|a| !a.is_empty()) {
                let k = name_key(alt);
                if k.contains(' ') {
                    full.insert(k, i);
                } else {
                    claimed.insert(k, i);
                }
            }
            if let Some(last) = name_key(f[0]).split(' ').rev().find(|w| !matches!(*w, "i" | "ii" | "iii" | "jr" | "sr")) {
                surnames.entry(last.to_string()).or_default().push(i);
            }
            let short = name_key(f[1]);
            if !short.contains(' ') {
                surnames.entry(short).or_default().push(i);
            } else {
                full.entry(short).or_insert(i);
            }
        }
        let mut surname: HashMap<String, usize> = surnames.into_iter()
            .filter_map(|(k, v)| { let mut v = v; v.dedup(); (v.len() == 1).then(|| (k, v[0])) }).collect();
        surname.extend(claimed);
        Composers { list, full, surname }
    })
}

pub fn known(i: usize) -> &'static Known {
    &composers().list[i]
}

/// A performing artist alone is not a writing credit. Check the recording
/// and the original tag too, so a corrected tag takes precedence.
pub fn recording_credit(artist: &str, title: &str, tag: &str) -> Option<(usize, &'static str)> {
    type Credits = HashMap<(String, String, String), (usize, &'static str)>;
    static CREDITS: OnceLock<Credits> = OnceLock::new();
    let credits = CREDITS.get_or_init(|| {
        include_str!("credits.txt").lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(|line| {
            let fields: Vec<_> = line.split('|').collect();
            let [artist, title, tag, composer, clean] = fields[..] else { panic!("Bad recording credit: {line}") };
            let id = find_composer(composer, false).expect("recording credit must name a known composer");
            ((fold(artist), fold(title), fold(tag)), (id, clean))
        }).collect()
    });
    credits.get(&(fold(artist), fold(title), fold(tag))).copied()
}

/// The listed composer a credit names. `loose` also accepts a bare surname
/// ("Satie"), which is safe in a title or a composer tag but not as an
/// artist (a band called "Glass").
pub fn find_composer(name: &str, loose: bool) -> Option<usize> {
    let c = composers();
    let k = name_key(name.trim());
    if k.is_empty() {
        return None;
    }
    if let Some(i) = c.full.get(&k) {
        return Some(*i);
    }
    if !loose {
        return None;
    }
    if let Some(i) = c.surname.get(&k) {
        return Some(*i);
    }
    // "J. Strauss II", "F. Chopin": initials and a surname.
    let words: Vec<&str> = k.split(' ').collect();
    if words.len() == 2 && words[0].len() <= 3 {
        let hit = c.full.iter().filter(|(full, _)| full.ends_with(&format!(" {}", words[1])) && full.starts_with(&words[0][..1])).map(|(_, i)| *i).collect::<Vec<_>>();
        if let Some(first) = hit.first()
            && hit.iter().all(|i| i == first)
        {
            return Some(*first);
        }
        return c.surname.get(words[1]).copied().filter(|i| c.list[*i].name.to_lowercase().starts_with(&words[0][..1]));
    }
    None
}

/// Rips often turn ":" and "/" into "_": "Clementi_ Sonatina No. 1".
fn unrip(s: &str) -> String {
    s.replace(" _ ", " / ").replace("_ ", ": ").replace('_', " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A title with a composer named at its front ("Satie: Gymnopédie No. 1",
/// "Chopin_ Nocturne", "Work _ Composer_ Work - Movement"): the composer
/// and the rest.
pub fn composer_in_title(title: &str) -> Option<(usize, String)> {
    // "Gymnopédie No. 1 _ Satie_ Gymnopédie No. 1 - Lent et douloureux"
    for (i, _) in title.match_indices(" _ ") {
        let rest = &title[i + 3..];
        if let Some((who, after)) = rest.split_once("_ ")
            && who.len() < 40
            && let Some(c) = find_composer(who, true)
        {
            return Some((c, unrip(after)));
        }
    }
    for sep in ["_ ", ": "] {
        if let Some((who, after)) = title.split_once(sep)
            && who.len() < 40
            && !after.trim().is_empty()
            && let Some(c) = find_composer(who, true)
        {
            return Some((c, unrip(after)));
        }
    }
    None
}

/// A composer Trill doesn't know, named the way rips name them: "Božičević_
/// Spring Passes", "Traditional_ Deep River". Only the "_ " form (a ripped
/// colon) counts, so "Peer Gynt: Morning Mood" doesn't make Peer Gynt a
/// composer.
pub fn unknown_composer_in_title(title: &str) -> Option<(String, String)> {
    let (who, rest) = title.split_once("_ ")?;
    let who = who.trim();
    let words = who.split_whitespace().count();
    let named = who.chars().next().is_some_and(char::is_uppercase)
        && (1..=4).contains(&words)
        && who.chars().all(|c| c.is_alphabetic() || matches!(c, ' ' | '.' | '-' | '\''));
    (named && !rest.trim().is_empty()).then(|| (who.to_string(), unrip(rest)))
}

const ROMAN: &[&str] = &["i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x", "xi", "xii", "xiii", "xiv", "xv", "xvi", "xvii", "xviii", "xix", "xx"];

fn roman(w: &str) -> Option<u16> {
    let l = w.to_ascii_lowercase();
    ROMAN.iter().position(|r| *r == l).map(|i| i as u16 + 1)
}

/// The number a movement starts with: "II. Andante", "3. Allegro",
/// "No. 4 Ständchen", "II: Molto vivace". `None` when it doesn't start so.
pub fn movement_number(part: &str) -> Option<u16> {
    let p = part.trim_start();
    let (head, tail) = p.split_at(p.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(p.len()));
    let marked = tail.starts_with('.') || tail.starts_with(':') || tail.starts_with(')') || tail.is_empty();
    if let Ok(n) = head.parse::<u16>() {
        return (marked || tail.starts_with(' ')).then_some(n).filter(|n| *n > 0 && *n < 200);
    }
    if let Some(n) = roman(head) {
        // "I am" is not a movement; "I. Allegro" and "II: Presto" are.
        return (tail.starts_with('.') || tail.starts_with(':') || (tail.is_empty() && head.len() > 1)).then_some(n);
    }
    if matches!(head.to_ascii_lowercase().as_str(), "no" | "nr" | "nos" | "part" | "pt" | "movement") {
        let rest = tail.trim_start_matches(['.', ' ']);
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse().ok();
    }
    None
}

/// Whether a title reads as part of something bigger rather than a piece
/// on its own: a numbered movement, an act or scene, a tempo marking.
pub fn looks_like_part(part: &str) -> bool {
    if movement_number(part).is_some() {
        return true;
    }
    let f = fold(part);
    let first = f.split(' ').next().unwrap_or("");
    matches!(first, "act" | "scene" | "akt" | "part" | "teil" | "movement" | "mvt" | "prelude" | "overture" | "finale" | "interlude"
        | "allegro" | "adagio" | "andante" | "largo" | "presto" | "lento" | "vivace" | "moderato" | "allegretto" | "andantino"
        | "larghetto" | "grave" | "scherzo" | "menuetto" | "minuet" | "menuet" | "rondo" | "tempo" | "molto" | "poco" | "maestoso" | "prestissimo"
        | "variation" | "var" | "aria" | "recitative" | "recitativo" | "chorus" | "coro")
        || f.starts_with("knee play")
}

/// Catalogue marks: "Op. 55", "BWV 1068", "K. 525", "D. 780".
const CATALOGUES: &[&str] = &["op", "opus", "bwv", "k", "kv", "d", "hob", "rv", "hwv", "s", "l", "woo", "sz", "bb", "twv", "wq", "h", "m", "b", "fs", "jw", "trv", "z", "g", "bvw", "cff", "sv"];

/// The catalogue mark in a title, tidied ("Op.55" -> "Op. 55").
pub fn catalogue(title: &str) -> Option<String> {
    let words: Vec<&str> = title.split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')' || c == ';').filter(|w| !w.is_empty()).collect();
    for (i, w) in words.iter().enumerate() {
        let (mark, num) = match w.find(|c: char| c.is_ascii_digit()) {
            Some(at) if at > 0 => (w[..at].trim_end_matches('.'), w[at..].to_string()),
            _ => (w.trim_end_matches('.'), words.get(i + 1).map(|s| s.to_string()).unwrap_or_default()),
        };
        let lower = mark.to_ascii_lowercase();
        if !CATALOGUES.contains(&lower.as_str()) {
            continue;
        }
        // Single letters are only marks when written "K. 525" or "K525",
        // and only "Op." means opus for sure.
        let num = num.trim_end_matches(['.', ':']);
        if !num.chars().next().is_some_and(|c| c.is_ascii_digit()) || (lower == "op" && !w.contains('.') && !w.chars().any(|c| c.is_ascii_digit()) && *w != "Op") {
            if lower == "op" && num.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                // "Op 55"
            } else {
                continue;
            }
        }
        if lower.len() == 1 && !w.ends_with('.') && !w.chars().any(|c| c.is_ascii_digit()) {
            continue;
        }
        let label = match lower.as_str() {
            "op" | "opus" => "Op.".to_string(),
            "bwv" | "bvw" => "BWV".to_string(),
            "hwv" | "rv" | "twv" | "woo" | "trv" | "jw" | "fs" | "sz" | "bb" | "sv" | "cff" => mark.to_ascii_uppercase(),
            "hob" => "Hob.".to_string(),
            "kv" => "K.".to_string(),
            _ => format!("{}.", mark.to_ascii_uppercase()),
        };
        // An opus can contain several separate works. Keep the piece number
        // even when the title has no independent numbering (Chopin nocturnes).
        if label == "Op." && num.parse::<u32>().is_ok() {
            let after = if w.bytes().any(|b| b.is_ascii_digit()) { i + 1 } else { i + 2 };
            if let Some(mark) = words.get(after) {
                let (mark, attached) = mark.split_once('.').unwrap_or((mark, ""));
                let n = if attached.is_empty() { words.get(after + 1).copied().unwrap_or("") } else { attached };
                if matches!(mark.to_ascii_lowercase().as_str(), "no" | "nr")
                    && let Ok(n) = n.trim_end_matches(['.', ':']).parse::<u16>()
                {
                    return Some(format!("Op. {num} No. {n}"));
                }
            }
        }
        return Some(format!("{label} {num}"));
    }
    None
}

/// A catalogue mark that names one work for sure ("BWV 1068", "K. 525"),
/// unlike an opus number, which can hold several. Folded, for a work key.
pub fn work_catalogue(title: &str) -> Option<String> {
    let c = catalogue(title)?;
    (!c.ends_with(" posth") && (!c.starts_with("Op.") || c.contains(" No. "))).then(|| format!("cat {}", fold(&c)))
}

/// What separates a work from its movement in a title.
fn split_work(title: &str) -> Option<(String, String)> {
    let dash = split_at_dash(title);
    // "Symphony 1- III. Menuetto: Allegro molto": the numbered movement
    // after the dash comes before the colon.
    if let Some((w, p)) = &dash
        && movement_number(p).is_some()
        && title.find(": ").is_none_or(|colon| w.len() < colon)
    {
        return dash;
    }
    // "Symphony No.3 In E Flat Major, Op.55: Allegro con brio"
    if let Some((w, p)) = title.split_once(": ")
        && w.trim().chars().count() >= 3
        && !looks_like_part(w)
        && !p.trim().is_empty()
    {
        return Some((w.trim().to_string(), p.trim().to_string()));
    }
    dash
}

/// "Symphony 1- II. Andante", "Sonatina, Op. 36 - II. Andante",
/// "16 Waltzes, Op. 39 - For Piano Duet - 15. In A Major".
fn split_at_dash(title: &str) -> Option<(String, String)> {
    let mut best = None;
    for (i, m) in title.match_indices('-') {
        let (w, rest) = (&title[..i], &title[i + m.len()..]);
        if !rest.starts_with(' ') || w.trim().len() < 3 {
            continue;
        }
        let p = rest.trim();
        let named = has_number_or_catalogue(w);
        if movement_number(p).is_some() || (named && !p.is_empty()) {
            best = Some((w.trim().to_string(), p.to_string()));
            if movement_number(p).is_some() {
                break;
            }
        }
    }
    best
}

fn has_number_or_catalogue(w: &str) -> bool {
    catalogue(w).is_some() || {
        let f = fold(w);
        f.split(' ').collect::<Vec<_>>().windows(2).any(|p| matches!(p[0], "no" | "nr" | "nos") && p[1].chars().all(|c| c.is_ascii_digit()))
    }
}

/// A track's title read as (work, movement). The work is `None` when the
/// title doesn't name one ("II. Andante", "Act I, Scene 2: Trial").
pub fn work_and_part(title: &str) -> (Option<String>, Option<String>) {
    let t = unrip(title);
    let (w, p) = match split_work(&t) {
        Some((w, p)) => (w, Some(p)),
        None if looks_like_part(&t) => return (None, Some(t)),
        None if let Some((w, p)) = split_numbered_part(&t) => (w, Some(p)),
        None => (t, None),
    };
    // "Suite bergamasque, L. 75 No. 3: Clair de lune": the number after the
    // catalogue mark is the piece within the set.
    if let Some((set, n)) = set_number(&w) {
        let part = match p {
            Some(p) => format!("{n}. {p}"),
            None => format!("No. {n}"),
        };
        return (Some(tidy_title(&set)), Some(part));
    }
    (Some(tidy_title(&w)), p)
}

/// "Estampes, L. 100 No. 1" -> ("Estampes, L. 100", 1). Not after an opus
/// ("Op. 27 No. 2" is a sonata of its own).
fn set_number(work: &str) -> Option<(String, u16)> {
    let w = work.trim();
    let digits = w.len() - w.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    let n: u16 = w[w.len() - digits..].parse().ok()?;
    let before = w[..w.len() - digits].trim_end();
    let lower = before.to_ascii_lowercase();
    let head = ["no.", "no", "nr.", "nr"].iter().find_map(|m| lower.strip_suffix(m).map(|_| before[..before.len() - m.len()].trim_end()))?;
    let head = head.trim_end_matches(',').trim_end();
    let cat = catalogue(head)?;
    if cat.starts_with("Op.") || !fold(head).ends_with(&fold(cat.split(' ').next_back().unwrap_or_default())) {
        return None;
    }
    Some((head.to_string(), n))
}

/// "Spring Passes, Pt. 1" -> ("Spring Passes", "Part 1").
fn split_numbered_part(t: &str) -> Option<(String, String)> {
    let trimmed = t.trim_end_matches(')');
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    let [.., mark, num] = words.as_slice() else { return None };
    let mark = mark.trim_start_matches('(').trim_end_matches('.').to_ascii_lowercase();
    let roman = !num.is_empty() && num.chars().all(|c| matches!(c, 'I' | 'V' | 'X'));
    if !matches!(mark.as_str(), "pt" | "part") || !(num.chars().all(|c| c.is_ascii_digit()) || roman) || words.len() < 3 {
        return None;
    }
    let work = words[..words.len() - 2].join(" ");
    let work = work.trim_end_matches([',', '-', ':', '(', ' ']).trim();
    (work.chars().count() >= 3).then(|| (work.to_string(), format!("Part {num}")))
}

/// "Symphony No.3 In E Flat Major, Op.55" -> "Symphony No. 3 in E flat major, Op. 55".
pub fn tidy_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let words: Vec<&str> = s.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let lower = w.to_ascii_lowercase();
        let next = words.get(i + 1).map(|n| n.to_ascii_lowercase()).unwrap_or_default();
        let key_next = next.len() == 1 && "abcdefg".contains(&next) || next.starts_with(|c: char| "abcdefg".contains(c)) && (next.ends_with("-flat") || next.ends_with("-sharp") || next.ends_with("-dur") || next.ends_with("-moll"));
        let mut done = false;
        for (from, to) in [("no.", "No. "), ("op.", "Op. "), ("nr.", "Nr. ")] {
            if let Some(rest) = lower.strip_prefix(from)
                && !rest.is_empty()
                && rest.starts_with(|c: char| c.is_ascii_digit())
            {
                out.push_str(to);
                out.push_str(&w[from.len()..]);
                done = true;
                break;
            }
        }
        if done {
            continue;
        }
        if matches!(lower.as_str(), "no." | "op." | "nr.") && next.starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(&format!("{}{}", lower[..1].to_ascii_uppercase(), &lower[1..]));
        } else if lower == "in" && i > 0 && key_next {
            out.push_str("in");
        } else if matches!(lower.as_str(), "major" | "minor" | "major," | "minor," | "flat" | "sharp") && i > 1 {
            out.push_str(&lower);
        } else {
            out.push_str(w);
        }
    }
    out
}

/// What makes two spellings of a work the same work: "Symphony No.3 In E
/// Flat Major, Op.55 \"Eroica\"" and "Symphony 3" both give "symphony 3".
pub fn work_key(title: &str) -> String {
    let no_brackets: String = {
        let mut depth = 0;
        let mut quote = false;
        title.chars().filter(|c| {
            match c {
                '(' | '[' => { depth += 1; false }
                ')' | ']' => { depth = (depth - 1i32).max(0); false }
                '"' | '“' | '”' | '«' | '»' => { quote = !quote; false }
                _ => depth == 0 && !quote,
            }
        }).collect()
    };
    let f = fold(&no_brackets);
    let words: Vec<&str> = f.split(' ').filter(|w| !w.is_empty()).collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        // Keys: "in e flat major", "in c sharp minor", "in d".
        if w == "in" && words.get(i + 1).is_some_and(|n| n.len() == 1 && "abcdefgh".contains(*n)) {
            i += 2;
            while words.get(i).is_some_and(|n| matches!(*n, "flat" | "sharp" | "major" | "minor" | "dur" | "moll" | "b" | "is")) {
                i += 1;
            }
            continue;
        }
        if matches!(w, "no" | "nr" | "nos" | "number") {
            i += 1;
            continue;
        }
        if CATALOGUES.contains(&w) && words.get(i + 1).is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit())) && (w.len() > 1 || matches!(w, "k" | "d" | "s" | "l")) {
            i += 2;
            // "Op. 9 No. 2": the number within the opus goes too.
            if words.get(i).is_some_and(|n| matches!(*n, "no" | "nr")) && words.get(i + 1).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())) {
                i += 2;
            }
            continue;
        }
        if w.len() > 2 && CATALOGUES.iter().any(|c| w.strip_prefix(c).is_some_and(|n| !n.is_empty() && n.chars().all(|ch| ch.is_ascii_digit())) && c.len() > 1) {
            i += 1;
            continue;
        }
        out.push(w);
        i += 1;
    }
    out.join(" ")
}

/// An album title as a work's name: "Symphony No.9 In D Minor - Norrington"
/// -> "Symphony No. 9 in D minor"; "Beethoven: Symphony 7" -> "Symphony 7".
pub fn album_as_work(album: &str) -> String {
    let mut t = unrip(album);
    if let Some((_, rest)) = composer_in_title(&t) {
        t = rest;
    }
    if let Some((w, _)) = t.split_once(" - ")
        && w.len() >= 3
    {
        t = w.to_string();
    }
    tidy_title(t.trim())
}

/// "London Philharmonic Orchestra (orchestra)" -> (name, role).
pub fn performer(credit: &str) -> (String, Option<String>) {
    let c = credit.trim();
    if let Some(open) = c.rfind(" (")
        && c.ends_with(')')
    {
        return (c[..open].trim().to_string(), Some(c[open + 2..c.len() - 1].trim().to_string()));
    }
    (c.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(i: Option<usize>) -> &'static str {
        i.map(|i| known(i).name).unwrap_or("-")
    }

    #[test]
    fn composers_by_any_spelling() {
        assert_eq!(name(find_composer("J.S. Bach", false)), "Johann Sebastian Bach");
        assert_eq!(name(find_composer("Bach, Johann Sebastian", false)), "Johann Sebastian Bach");
        assert_eq!(name(find_composer("Bach", true)), "Johann Sebastian Bach");
        assert_eq!(name(find_composer("Bach", false)), "-");
        assert_eq!(name(find_composer("Ludwig van Beethoven", false)), "Ludwig van Beethoven");
        assert_eq!(name(find_composer("Antonin Dvorak", false)), "Antonín Dvořák");
        assert_eq!(name(find_composer("Dvořák", true)), "Antonín Dvořák");
        assert_eq!(name(find_composer("Satie", true)), "Erik Satie");
        assert_eq!(name(find_composer("Franz Xaver Süßmayr", false)), "Franz Xaver Süssmayr");
        assert_eq!(name(find_composer("Johann Strauss", false)), "Johann Strauss II");
        assert_eq!(name(find_composer("Strauss", true)), "-");
        assert_eq!(name(find_composer("Scarlatti", true)), "Domenico Scarlatti");
        assert_eq!(name(find_composer("Glass", false)), "-");
        assert_eq!(name(find_composer("Philip Glass", false)), "Philip Glass");
        assert_eq!(name(find_composer("Tchaikovsky", true)), "Pyotr Ilyich Tchaikovsky");
        assert_eq!(name(find_composer("Schumann", true)), "Robert Schumann");
        assert_eq!(name(find_composer("Williams", true)), "-");
        assert_eq!(name(find_composer("F. Chopin", true)), "Frédéric Chopin");
        assert_eq!(name(find_composer("David Bowie", true)), "-");
        assert_eq!(name(find_composer("Пётр Ильич Чайковский", true)), "Pyotr Ilyich Tchaikovsky");
        assert_eq!(name(find_composer("Сергей Васильевич Рахманинов", true)), "Sergei Rachmaninoff");
    }

    #[test]
    fn ripped_titles() {
        let (c, rest) = composer_in_title("Sonatina No. 1 in C Major, Op. 36 _ Clementi_ Sonatina No. 1 in C Major, Op. 36 - II. Andante").unwrap();
        assert_eq!(known(c).name, "Muzio Clementi");
        assert_eq!(work_and_part(&rest), (Some("Sonatina No. 1 in C major, Op. 36".into()), Some("II. Andante".into())));
        let (c, rest) = composer_in_title("Chopin_ Nocturne No. 20 in C-Sharp Minor, Op. posth").unwrap();
        assert_eq!(known(c).name, "Frédéric Chopin");
        assert_eq!(work_and_part(&rest).0.unwrap(), "Nocturne No. 20 in C-Sharp minor, Op. posth");
        let (_, rest) = composer_in_title("16 Waltzes, Op. 39 - For Piano Duet _ Brahms_ 16 Waltzes, Op. 39 - For Piano Duet - 15. In A Major").unwrap();
        assert_eq!(work_and_part(&rest), (Some("16 Waltzes, Op. 39 - For Piano Duet".into()), Some("15. In A Major".into())));
        let (c, rest) = composer_in_title("Préludes _ Book 1, L.117 _ Debussy_ Préludes _ Book 1, L.117 - 8. La fille aux cheveux de lin").unwrap();
        assert_eq!(known(c).name, "Claude Debussy");
        assert_eq!(work_and_part(&rest), (Some("Préludes / Book 1, L.117".into()), Some("8. La fille aux cheveux de lin".into())));
        let (_, rest) = composer_in_title("Gymnopédie No. 1 _ Satie_ Gymnopédie No. 1 - Lent et douloureux").unwrap();
        assert_eq!(work_and_part(&rest), (Some("Gymnopédie No. 1".into()), Some("Lent et douloureux".into())));
        let (_, rest) = composer_in_title("6 Moments musicaux, Op. 94, D. 780 _ Schubert_ 6 Moments musicaux, Op. 94, D. 780 - No. 3 in F Minor (Allegro moderato)").unwrap();
        assert_eq!(work_and_part(&rest).1.unwrap(), "No. 3 in F Minor (Allegro moderato)");
        assert!(composer_in_title("Winter Ferry RW").is_none());
        assert_eq!(unknown_composer_in_title("Božičević_ Thousand Pines, One Moon_ Adagio"),
            Some(("Božičević".into(), "Thousand Pines, One Moon: Adagio".into())));
        assert_eq!(unknown_composer_in_title("Traditional_ Deep River (Arr. Coleridge-Taylor, Kanneh-Mason)").unwrap().0, "Traditional");
        assert!(unknown_composer_in_title("Peer Gynt: Morning Mood").is_none());
        assert!(unknown_composer_in_title("Lemon, Honey, Ginger (Unplugged Pt. 3)").is_none());
        assert!(composer_in_title("Silver Bells - J. Livingston/R. Evans").is_none());
    }

    #[test]
    fn works_and_movements() {
        assert_eq!(work_and_part("Symphony No.3 In E Flat Major, Op.55: Scherzo. Allegro vivace"),
            (Some("Symphony No. 3 in E flat major, Op. 55".into()), Some("Scherzo. Allegro vivace".into())));
        assert_eq!(work_and_part("Symphony 1- III. Menuetto: Allegro molto e vivace"),
            (Some("Symphony 1".into()), Some("III. Menuetto: Allegro molto e vivace".into())));
        assert_eq!(work_and_part("Symphony 1- II. Andante cantibile con moto"), (Some("Symphony 1".into()), Some("II. Andante cantibile con moto".into())));
        assert_eq!(work_and_part("II: Molto Vivace - Presto - Molto Vivace - Presto"), (None, Some("II: Molto Vivace - Presto - Molto Vivace - Presto".into())));
        assert_eq!(work_and_part("Act I, Scene 2: Trial"), (None, Some("Act I, Scene 2: Trial".into())));
        assert_eq!(work_and_part("Spring Passes, Pt. 2"), (Some("Spring Passes".into()), Some("Part 2".into())));
        assert_eq!(work_and_part("Suite bergamasque, L. 75 No. 3: Clair de lune"), (Some("Suite bergamasque, L. 75".into()), Some("3. Clair de lune".into())));
        assert_eq!(work_and_part("Preludes, Book I, L. 117 No. 10"), (Some("Preludes, Book I, L. 117".into()), Some("No. 10".into())));
        assert_eq!(work_and_part("Piano Sonata No. 14 in C-Sharp Minor, Op. 27 No. 2: I. Adagio sostenuto").0.as_deref(), Some("Piano Sonata No. 14 in C-Sharp minor, Op. 27 No. 2"));
        assert_eq!(work_key("Nocturne No. 2 in E-Flat major, Op. 9 No. 2"), work_key("Nocturne No. 2"));
        assert_eq!(work_and_part("Akhnaten: Act I, Scene 1. \"Funeral of Amenhotep III\"").0.unwrap(), "Akhnaten");
        assert_eq!(work_and_part("Orchestral Suite no. 3: Air"), (Some("Orchestral Suite No. 3".into()), Some("Air".into())));
        assert_eq!(work_and_part("Prometheus Overture, Op.43"), (Some("Prometheus Overture, Op. 43".into()), None));
        assert_eq!(work_and_part("Silver Bells - J. Livingston/R. Evans"), (Some("Silver Bells - J. Livingston/R. Evans".into()), None));
        assert_eq!(work_and_part("I Am the Walrus").1, None);
        assert_eq!(movement_number("IV. Finale"), Some(4));
        assert_eq!(movement_number("No. 4 Ständchen"), Some(4));
        assert_eq!(movement_number("I am"), None);
    }

    #[test]
    fn same_work_different_spellings() {
        assert_eq!(work_key("Symphony No.3 In E Flat Major, Op.55"), "symphony 3");
        assert_eq!(work_key("Symphony 3"), "symphony 3");
        assert_eq!(work_key("Symphony No. 3 in E-flat major, Op. 55 \"Eroica\""), "symphony 3");
        assert_eq!(work_key("Symphony No.9 In D Minor"), "symphony 9");
        assert_eq!(work_key("Orchestral Suite No. 3 in D major, BWV 1068"), "orchestral suite 3");
        assert_eq!(work_key("Eine kleine Nachtmusik, K. 525"), "eine kleine nachtmusik");
        assert_ne!(work_key("Symphony No. 5"), work_key("Symphony No. 6"));
    }

    #[test]
    fn recording_credits_require_artist_title_and_original_tag() {
        let title = "Nocturne in E-flat major, op. 9, no. 2";
        let credit = |a, t, c| name(recording_credit(a, t, c).map(|(i, _)| i));
        assert_eq!(credit("Fryderyk Chopin", title, "Max Cameron"), "Frédéric Chopin");
        assert_eq!(credit("Another artist", title, "Max Cameron"), "-");
        assert_eq!(credit("LP Duo", "Coast", ""), "Sonja Lončar & Andrija Pavlović");
        assert_eq!(credit("LP Duo", "Coast", "Another composer"), "-");
        assert_eq!(credit("LP Duo", "Spring Passes", ""), "-");
        assert_eq!(name(find_composer("Andy Pavlov", false)), "Andrija Pavlović");
        assert_eq!(name(find_composer("Pavlović", true)), "Andrija Pavlović");
        assert_eq!(name(find_composer("Božičević", true)), "Ivan Božičević");
        assert_eq!(known(find_composer("Lawson", true).unwrap()).period, "Contemporary");
        assert_eq!(known(find_composer("Stanley Myers", true).unwrap()).period, "Modern");
    }

    #[test]
    fn numbered_works_in_one_opus() {
        let title = "Nocturne in E-flat major, op. 9, no. 2";
        assert_eq!(work_catalogue(title).as_deref(), Some("cat op 9 no 2"));
        assert_eq!(work_catalogue(title), work_catalogue("Nocturne Op.9 No.2"));
        assert_eq!(work_catalogue(title), work_catalogue("Nocturne No. 2 in E flat, Op. 9 No. 2"));
        assert_ne!(work_catalogue(title), work_catalogue("Nocturne in B major, Op. 9 No. 3"));
        assert_ne!(work_catalogue(title), work_catalogue("Nocturne in F-sharp major, Op. 15 No. 2"));
    }

    #[test]
    fn catalogue_marks() {
        assert_eq!(catalogue("Symphony No.3 In E Flat Major, Op.55").as_deref(), Some("Op. 55"));
        assert_eq!(catalogue("Orchestersuite Nr. 3 D-Dur, BWV 1068: II. Air").as_deref(), Some("BWV 1068"));
        assert_eq!(catalogue("Eine kleine Nachtmusik, K. 525").as_deref(), Some("K. 525"));
        assert_eq!(catalogue("6 Moments musicaux, Op. 94, D. 780").as_deref(), Some("Op. 94"));
        assert_eq!(catalogue("Préludes / Book 1, L.117").as_deref(), Some("L. 117"));
        assert_eq!(catalogue("Symphony No. 5"), None);
        assert_eq!(catalogue("Plan B 2"), None);
        assert_eq!(work_catalogue("Orchestersuite Nr. 3 D-Dur, BWV 1068: II. Air").as_deref(), Some("cat bwv 1068"));
        assert_eq!(work_catalogue("Suite No. 3 in D major, BWV 1068").as_deref(), Some("cat bwv 1068"));
        assert_eq!(work_catalogue("Symphony No.3 In E Flat Major, Op.55"), None);
    }

    #[test]
    fn albums_as_works() {
        assert_eq!(album_as_work("Symphony No.9 In D Minor - Norrington"), "Symphony No. 9 in D minor");
        assert_eq!(album_as_work("Akhnaten"), "Akhnaten");
    }

    #[test]
    fn forms() {
        assert_eq!(form("Symphony No. 3 in E flat major, Op. 55"), Some("Symphonies"));
        assert_eq!(form("Nocturne No. 20 in C-Sharp minor"), Some("Keyboard"));
        assert_eq!(form("Suite No. 3 in D major, BWV 1068"), Some("Dances & suites"));
        assert_eq!(form("Akhnaten"), None);
        assert_eq!(form("Coriolan Overture, Op. 62"), Some("Orchestral"));
        assert_eq!(form("Adagio for Strings and Organ in G minor"), Some("Orchestral"));
        assert_eq!(form("24 Variations on \"Venni Amore\""), Some("Keyboard"));
        assert_eq!(form("String Quartet No. 8"), Some("Chamber"));
        assert_eq!(form("Requiem in D minor, K. 626"), Some("Choral"));
    }

    #[test]
    fn performer_roles() {
        assert_eq!(performer("London Philharmonic Orchestra (orchestra)"), ("London Philharmonic Orchestra".into(), Some("orchestra".into())));
        assert_eq!(performer("Lang Lang"), ("Lang Lang".into(), None));
    }

    #[test]
    fn imports_sort_classical_from_pop() {
        let song = |genre: &str, composer: Option<&str>, artist: &str, title: &str| ImportSong {
            genres: vec![genre.into()], composers: composer.map(|c| vec![c.to_string()]).unwrap_or_default(),
            artists: vec![artist.into()], title: title.into(),
        };
        // Composer tags, as on Benjamin Alard's Bach.
        let bach: Vec<_> = (0..4).map(|_| song("Classical", Some("Johann Sebastian Bach"), "Benjamin Alard", "Toccata in D Minor, BWV 565")).collect();
        assert!(import_is_classical("Bach - Complete Keyboard Edition, Vol. 5", &bach));
        // No composer tags, but the album is named for him.
        let messiah: Vec<_> = (0..4).map(|_| song("Classical", None, "London Philharmonic Orchestra", "I. Overture")).collect();
        assert!(import_is_classical("Handel's Messiah Complete", &messiah));
        // Texas tagged "Opera" throughout: no composer Trill knows.
        let texas: Vec<_> = ["Say What You Want", "Summer Son", "Halo"].iter().map(|t| song("Opera", None, "Texas", t)).collect();
        assert!(!import_is_classical("Greatest Hits", &texas));
        // Queen credit a composer, but it isn't a classical genre.
        assert!(!import_is_classical("A Night at the Opera", &[song("Rock", Some("Freddie Mercury"), "Queen", "Bohemian Rhapsody")]));
    }
}

