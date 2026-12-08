//! Which songs count as explicit.
//!
//! A song is explicit when someone marked it so in Trill, otherwise when its
//! file's parental advisory tag says so, otherwise when its lyrics use a word
//! or phrase from `lyrics.explicit_words`. A "clean" advisory tag beats the
//! lyrics: lyrics sites give radio edits the uncensored words.
//!
//! `flags::EXPLICIT` holds the verdict, so every filter only reads that bit;
//! `TAG_EXPLICIT`, `CLEAN` and `LYRICS_EXPLICIT` record why.

use super::*;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Strong words only. `*` at the end matches any ending; mild words (hell,
/// damn, ass) are deliberately left out.
pub const DEFAULT_WORDS: &[&str] = &[
    "fuck*", "motherfuck*", "f*ck*", "f**k*", "fck*", "shit*", "bullshit*", "sh*t*", "cunt*", "bitch*", "b*tch*",
    "nigga*", "nigger*", "whore*", "slut*", "twat*", "wank*", "faggot*", "dickhead*", "cocksuck*",
];

#[derive(Debug)]
struct Pattern {
    words: Vec<(String, bool)>,
}

#[derive(Debug, Default)]
pub struct Words {
    patterns: Vec<Pattern>,
}

impl Words {
    pub fn new<S: AsRef<str>>(list: &[S]) -> Words {
        let patterns = list.iter().filter_map(|entry| {
            let words: Vec<(String, bool)> = tokens(entry.as_ref()).map(|token| {
                match token.strip_suffix('*').filter(|stem| !stem.is_empty()) {
                    Some(stem) => (stem.to_string(), true),
                    None => (token, false),
                }
            }).collect();
            (!words.is_empty()).then_some(Pattern { words })
        }).collect();
        Words { patterns }
    }

    /// Does `text` use any of the words or phrases?
    pub fn matches(&self, text: &str) -> bool {
        let words: Vec<String> = tokens(text).collect();
        self.patterns.iter().any(|p| {
            words.windows(p.words.len()).any(|run| {
                run.iter().zip(&p.words).all(|(word, (want, prefix))| {
                    if *prefix { word.starts_with(want.as_str()) } else { word == want }
                })
            })
        })
    }
}

/// Lower-case words; `*` stays inside a word so "f*ck" is one word.
fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’' || c == '*'))
        .map(|w| w.trim_matches(|c| c == '\'' || c == '’').to_lowercase())
        .filter(|w| !w.is_empty() && w != "*")
}

static WORDS: OnceLock<Words> = OnceLock::new();

/// Songs that have just become explicit are sent here, so the server can
/// take them out of age-restricted players' queues straight away.
static NEWLY_EXPLICIT: OnceLock<tokio::sync::mpsc::UnboundedSender<Vec<TrackId>>> = OnceLock::new();

pub fn on_newly_explicit(tx: tokio::sync::mpsc::UnboundedSender<Vec<TrackId>>) {
    let _ = NEWLY_EXPLICIT.set(tx);
}

/// Do these words use an explicit word or phrase?
pub fn text_explicit(text: &str) -> bool {
    words().matches(text)
}

/// Use the configured word list (call once at startup; the default list
/// applies until then).
pub fn configure<S: AsRef<str>>(list: &[S]) {
    let _ = WORDS.set(Words::new(list));
}

fn words() -> &'static Words {
    WORDS.get_or_init(|| Words::new(DEFAULT_WORDS))
}

/// Do the track's lyrics (any sidecar, or the lyrics database) use an explicit word?
pub fn lyrics_explicit(audio: &Path) -> bool {
    ["lrc", "txt"].iter().any(|ext| {
        std::fs::read_to_string(audio.with_extension(ext)).is_ok_and(|text| words().matches(&lyrics::parse(&text).plain))
    }) || lyrics::stored(audio).is_some_and(|l| words().matches(&l.plain))
}

/// The flags with `EXPLICIT` set from the reasons and any override.
/// Why a song is (or isn't) explicit, for people.
pub fn reason(fl: u8, marked: Option<bool>) -> &'static str {
    match marked {
        Some(true) => "marked explicit",
        Some(false) => "marked clean",
        None if fl & flags::TAG_EXPLICIT != 0 => "tagged explicit",
        None if fl & flags::CLEAN != 0 => "tagged clean",
        None if fl & flags::LYRICS_EXPLICIT != 0 => "explicit lyrics",
        None => "",
    }
}

pub fn verdict(fl: u8, marked: Option<bool>) -> u8 {
    let explicit = marked.unwrap_or(
        fl & flags::TAG_EXPLICIT != 0 || (fl & flags::LYRICS_EXPLICIT != 0 && fl & flags::CLEAN == 0)
    );
    if explicit { fl | flags::EXPLICIT } else { fl & !flags::EXPLICIT }
}

pub fn marked(c: &Connection, path: &str) -> DbResult<Option<bool>> {
    c.query_row("SELECT explicit FROM explicit_marks WHERE path = ?1", [path], |r| r.get::<_, i64>(0).map(|v| v != 0)).optional()
}

/// Bump when the rules change, so the library is checked again.
const RULES_VERSION: u32 = 2;

impl Library {
    /// Check these tracks' lyrics again and update their verdicts and their
    /// albums. Returns the tracks whose verdict changed.
    pub fn refresh_explicit(&self, ids: &[TrackId]) -> Vec<TrackId> {
        let tracks: Vec<(TrackId, PathBuf, u8)> = self.tracks_info(ids).into_iter()
            .filter(|t| t.kind == Kind::Music).map(|t| (t.id, t.path.clone(), t.flags)).collect();
        let checked: Vec<(TrackId, String, u8)> = tracks.into_iter().map(|(id, path, fl)| {
            let lyrics = if lyrics_explicit(&path) { flags::LYRICS_EXPLICIT } else { 0 };
            (id, path.to_string_lossy().into_owned(), (fl & !flags::LYRICS_EXPLICIT) | lyrics)
        }).collect();
        self.store_explicit(checked)
    }

    fn store_explicit(&self, checked: Vec<(TrackId, String, u8)>) -> Vec<TrackId> {
        let changed = self.write_explicit(checked);
        if !changed.is_empty() {
            // Parental views are rebuilt for the new generation.
            self.bump_generation();
        }
        changed
    }

    fn write_explicit(&self, checked: Vec<(TrackId, String, u8)>) -> Vec<TrackId> {
        self.db.write(|c| {
            let tx = c.transaction()?;
            let mut changed = Vec::new();
            let mut now_explicit = Vec::new();
            let mut albums = HashSet::new();
            for (id, path, fl) in checked {
                let fl = verdict(fl, marked(&tx, &path)?);
                let (old, album): (i64, Option<i64>) =
                    tx.query_row("SELECT flags, album_id FROM tracks WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if old as u8 == fl {
                    continue;
                }
                tx.execute("UPDATE tracks SET flags = ?2 WHERE id = ?1", params![id, fl as i64])?;
                if (old as u8 ^ fl) & flags::EXPLICIT != 0 {
                    changed.push(id);
                    albums.extend(album);
                    if fl & flags::EXPLICIT != 0 {
                        now_explicit.push(id);
                    }
                }
            }
            for album in albums {
                tx.execute(
                    "UPDATE albums SET explicit = (SELECT COUNT(*) FROM tracks WHERE album_id = ?1 AND (flags & 1) != 0) WHERE id = ?1",
                    [album],
                )?;
            }
            tx.commit()?;
            if !now_explicit.is_empty() {
                tracing::info!("songs now explicit: {now_explicit:?}");
                if let Some(tx) = NEWLY_EXPLICIT.get() {
                    let _ = tx.send(now_explicit);
                }
            }
            Ok(changed)
        }).unwrap_or_else(|e| {
            tracing::error!("could not save explicit verdicts: {e}");
            Vec::new()
        })
    }

    /// Mark a song explicit or clean by hand, or (None) go back to its tags
    /// and lyrics. Returns whether its verdict changed.
    pub fn mark_explicit(&self, id: TrackId, explicit: Option<bool>) -> bool {
        let Some(t) = self.track(id) else { return false };
        let path = t.path.to_string_lossy().into_owned();
        let saved = self.db.write(|c| match explicit {
            Some(v) => c.execute(
                "INSERT INTO explicit_marks(path, explicit) VALUES(?1, ?2) ON CONFLICT(path) DO UPDATE SET explicit = ?2",
                params![path, v as i64],
            ),
            None => c.execute("DELETE FROM explicit_marks WHERE path = ?1", [&path]),
        });
        saved.is_ok() && !self.store_explicit(vec![(id, path, t.flags)]).is_empty()
    }

    /// Whether a song was marked explicit or clean by hand.
    pub fn explicit_mark(&self, t: &TrackInfo) -> Option<bool> {
        self.db.read(|c| marked(c, &t.path.to_string_lossy())).ok().flatten()
    }

    /// Check every song's lyrics when the word list or rules have changed
    /// since the last check. Returns how many songs changed.
    pub fn explicit_pass<S: AsRef<str>>(&self, list: &[S]) -> Option<usize> {
        let mut key = format!("v{RULES_VERSION}");
        for word in list {
            key.push('\u{1f}');
            key.push_str(word.as_ref());
        }
        let done: Option<String> = self.db.read(|c| {
            c.query_row("SELECT value FROM settings WHERE key = 'explicit_rules'", [], |r| r.get(0)).optional()
        }).ok().flatten();
        if done.as_deref() == Some(key.as_str()) {
            return None;
        }
        let ids: Vec<TrackId> = self.db.read(|c| {
            let mut st = c.prepare("SELECT id FROM tracks WHERE kind = 0")?;
            st.query_map([], |r| r.get(0))?.collect()
        }).unwrap_or_default();
        let changed: usize = ids.chunks(500).map(|chunk| self.refresh_explicit(chunk).len()).sum();
        let _ = self.db.write(|c| c.execute(
            "INSERT INTO settings(key, value) VALUES('explicit_rules', ?1) ON CONFLICT(key) DO UPDATE SET value = ?1", [&key],
        ));
        Some(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_whole_words_and_endings() {
        let w = Words::new(DEFAULT_WORDS);
        assert!(w.matches("What the FUCK is this"));
        assert!(w.matches("motherfuckers everywhere"));
        assert!(w.matches("she's a b*tch"));
        assert!(w.matches("Holy shit!"));
        assert!(!w.matches("I went to class in Scunthorpe"));
        assert!(!w.matches("What the hell, damn it"));
        assert!(!w.matches("Pussycat, pussycat, where have you been"));
    }

    #[test]
    fn phrases() {
        let w = Words::new(&["blow job", "go to hell*"]);
        assert!(w.matches("a blow\njob"));
        assert!(w.matches("Go to hell, hellcats"));
        assert!(!w.matches("blow out the candles, job done"));
    }

    #[test]
    fn verdicts() {
        use flags::*;
        assert_eq!(verdict(LYRICS_EXPLICIT, None) & EXPLICIT, EXPLICIT);
        assert_eq!(verdict(LYRICS_EXPLICIT | CLEAN, None) & EXPLICIT, 0);
        assert_eq!(verdict(TAG_EXPLICIT, Some(false)) & EXPLICIT, 0);
        assert_eq!(verdict(0, Some(true)) & EXPLICIT, EXPLICIT);
    }
}
