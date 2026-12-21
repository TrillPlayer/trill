//! Wikipedia for Trill: introductions to artists, authors, albums, book
//! series and classical works, and artists' photos, from the English Wikipedia.

use serde_json::{Value, json};

const SERVICE: &str = "Wikipedia";

const MUSICIANS: &[&str] = &["band", "singer", "musician", "rapper", "group", "dj", "composer", "songwriter", "duo", "artist",
    "producer", "orchestra", "guitarist", "pianist", "musical", "trio", "quartet", "ensemble", "choir", "conductor", "vocalist"];
const WRITERS: &[&str] = &["author", "novelist", "writer", "poet", "journalist", "playwright", "screenwriter", "historian",
    "comedian", "broadcaster", "illustrator", "biographer", "essayist", "columnist", "actor", "actress", "presenter"];
const SERIES: &[&str] = &["series", "novels", "books", "franchise", "sitcom", "comedy", "trilogy", "saga"];
const ALBUMS: &[&str] = &["album", "ep", "soundtrack", "compilation", "mixtape", "recording"];
const WORKS: &[&str] = &["composition", "compositions", "symphony", "concerto", "opera", "sonata", "suite", "piece", "pieces", "ballet",
    "oratorio", "mass", "requiem", "cantata", "song", "songs", "cycle", "quartet", "overture", "nocturne", "prelude", "preludes", "work",
    "works", "waltz", "waltzes", "fugue", "variations", "etude", "etudes", "rhapsody", "march", "serenade", "anthem", "motet", "operetta"];

/// "Ludwig van Beethoven" -> "beethoven"; "Johann Strauss II" -> "strauss".
fn surname(composer: &str) -> String {
    fold(composer).split(' ').rev().find(|w| !matches!(*w, "i" | "ii" | "iii" | "jr" | "sr")).unwrap_or_default().to_string()
}

/// The article about a classical work: "Symphony No. 5 (Beethoven)",
/// "Gymnopédies", "Orchestral suites (Bach)". The search must find a page
/// that names the composer (in its title or short description) and
/// shares a word with the work's title.
fn work_page(composer: &str, work: &str, catalogue: &str) -> Result<Option<String>, String> {
    let who = surname(composer);
    if who.is_empty() || work.trim().is_empty() {
        return Ok(None);
    }
    // "Symphony No. 3 in E flat major, Op. 55" searches better without the key.
    let plain = work.split(" in ").next().unwrap_or(work).split(" - ").next().unwrap_or(work).trim();
    let words: Vec<String> = fold(plain).split(' ').filter(|w| w.len() > 2 && !matches!(*w, "the" | "and" | "for")).map(str::to_string).collect();
    // A catalogue number finds the work's own page ("BWV 1068" -> the
    // orchestral suites), where a title can land on a list of works.
    let mut queries = vec![format!("{plain} {who}"), format!("{work} {composer}")];
    if !catalogue.is_empty() && !catalogue.starts_with("Op.") {
        queries.insert(0, format!("{catalogue} {who}"));
    }
    // With a catalogue number, a page only counts when its introduction
    // gives that number (or a range holding it, as "BWV 1066–1069"): the
    // English Suites share the word "suite" with the orchestral suites.
    let check = !catalogue.is_empty() && !catalogue.starts_with("Op.");
    for q in queries {
        let Some(r) = get_json(&format!("https://en.wikipedia.org/w/rest.php/v1/search/page?q={}&limit=6", enc(&q)), 300)? else { continue };
        let hits = r["pages"].as_array().into_iter().flatten().filter(|p| {
            let title = fold(p["title"].as_str().unwrap_or(""));
            let desc = p["description"].as_str().unwrap_or("");
            let about = format!("{title} {}", fold(desc));
            about.split(' ').any(|w| w == who)
                && title.split(' ').any(|w| words.iter().any(|x| x == w || (x.len() > 4 && w.starts_with(&x[..x.len() - 1]))))
                && (has_word(desc, WORKS) || has_word(&title, WORKS) || title.contains(&format!("({who})")))
                && !has_word(desc, &["album", "film", "band", "song by"])
                && !title.starts_with("list of") && !title.starts_with("lists of")
        }).filter_map(|p| p["key"].as_str().map(str::to_string)).take(3).collect::<Vec<_>>();
        for key in hits {
            if !check {
                return Ok(Some(key));
            }
            let Some(sum) = get_json(&format!("https://en.wikipedia.org/api/rest_v1/page/summary/{}", enc(&key)), 300)? else { continue };
            if covers(sum["extract"].as_str().unwrap_or_default(), catalogue) {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

/// Whether `text` gives catalogue number `cat` ("BWV 1068"), alone or in a
/// range ("BWV 1066–1069").
fn covers(text: &str, cat: &str) -> bool {
    let Some((mark, num)) = cat.rsplit_once(' ') else { return false };
    let Ok(want) = num.parse::<u32>() else { return false };
    let mark = mark.trim_end_matches('.').to_lowercase();
    let lower = text.to_lowercase().replace(['\u{2013}', '\u{2014}'], "-");
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(at) = lower[from..].find(&mark) {
        let start = from + at;
        from = start + mark.len();
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let rest = lower[from..].trim_start_matches(['.', ' ']);
        let first: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(a) = first.parse::<u32>() else { continue };
        let after = rest[first.len()..].trim_start();
        let b = after.strip_prefix('-').map(|r| r.trim_start().chars().take_while(char::is_ascii_digit).collect::<String>())
            .and_then(|d| d.parse::<u32>().ok()).unwrap_or(a);
        if a == want || (a < want && want <= b) {
            return true;
        }
    }
    false
}

fn has_word(text: &str, words: &[&str]) -> bool {
    let lower = text.to_lowercase();
    lower.split(|c: char| !c.is_alphanumeric()).any(|w| words.contains(&w))
}

/// The article titled `name` (or "name (…)") whose short description has one
/// of `words` (and `also`, if given): its summary text, link and image.
fn summary(name: &str, words: &[&str], also: Option<&str>) -> Result<Option<(String, String, Option<String>)>, String> {
    let Some(key) = find_page(name, words, also)? else { return Ok(None) };
    let Some(sum) = get_json(&format!("https://en.wikipedia.org/api/rest_v1/page/summary/{}", enc(&key)), 300)? else { return Ok(None) };
    let text = sum["extract"].as_str().unwrap_or_default().to_string();
    if text.len() < 20 {
        return Ok(None);
    }
    let url = sum["content_urls"]["desktop"]["page"].as_str().map(str::to_string).unwrap_or_else(|| format!("https://en.wikipedia.org/wiki/{key}"));
    Ok(Some((text, url, sum["thumbnail"]["source"].as_str().map(str::to_string))))
}

/// Sections that are lists or tables in the article, which read badly as text
/// (credits and dates come from other providers).
const SKIP_SECTIONS: &[&str] = &["track listing", "personnel", "charts", "weekly charts", "year end charts", "year-end charts", "certifications",
    "certifications and sales", "references", "external links", "notes", "see also", "release history", "sources", "bibliography",
    "further reading", "footnotes", "citations", "accolades", "credits", "chart positions", "sales and certifications", "track list"];

/// The whole article as plain text: the introduction, then each section
/// worth reading as a "## Heading" line and its paragraphs.
fn article(key: &str) -> Result<Option<(String, String)>, String> {
    let url = format!("https://en.wikipedia.org/w/api.php?action=query&prop=extracts&explaintext=1&exsectionformat=wiki&redirects=1&format=json&formatversion=2&titles={}", enc(key));
    let Some(v) = get_json(&url, 300)? else { return Ok(None) };
    let Some(page) = v["query"]["pages"].as_array().and_then(|p| p.first()) else { return Ok(None) };
    let raw = page["extract"].as_str().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let (mut skip_level, mut pending): (usize, Option<String>) = (0, None);
    for line in raw.lines().map(str::trim) {
        if line.starts_with("==") && line.ends_with("==") {
            let level = line.chars().take_while(|c| *c == '=').count();
            let heading = line.trim_matches('=').trim().to_string();
            if skip_level > 0 && level > skip_level {
                continue;
            }
            skip_level = if SKIP_SECTIONS.contains(&heading.to_lowercase().as_str()) { level } else { 0 };
            pending = (skip_level == 0).then(|| format!("{} {heading}", "#".repeat(level.clamp(2, 4))));
            continue;
        }
        if skip_level > 0 || line.is_empty() {
            continue;
        }
        if let Some(h) = pending.take() {
            out.push(h);
        }
        out.push(line.to_string());
    }
    let text = out.join("\n\n");
    if text.len() < 20 {
        return Ok(None);
    }
    let title = page["title"].as_str().unwrap_or(key).replace(' ', "_");
    Ok(Some((text, format!("https://en.wikipedia.org/wiki/{}", enc(&title)))))
}

/// The key of the article titled `name` (or "name (…)") whose short
/// description has one of `words` (and `also`, if given).
fn find_page(name: &str, words: &[&str], also: Option<&str>) -> Result<Option<String>, String> {
    let Some(r) = get_json(&format!("https://en.wikipedia.org/w/rest.php/v1/search/title?q={}&limit=8", enc(name)), 300)? else { return Ok(None) };
    let want = fold(name);
    let page = r["pages"].as_array().into_iter().flatten().find(|p| {
        let title = p["title"].as_str().unwrap_or("");
        let desc = p["description"].as_str().unwrap_or("");
        let base = title.split(" (").next().unwrap_or(title);
        let kind = title.split_once(" (").map(|(_, k)| k).unwrap_or("");
        // "Muse (band)", or "Muse" described as a band, not the Greek Muses.
        fold(base) == want && (has_word(desc, words) || has_word(kind, words))
            && also.is_none_or(|a| fold(desc).contains(&fold(a)) || fold(kind).contains(&fold(a)))
    });
    Ok(page.and_then(|p| p["key"].as_str()).map(str::to_string))
}

fn person(input: &Value) -> Result<Option<(String, String, Option<String>)>, String> {
    summary(&input_text(input, "artist"), if input["author"] == true { WRITERS } else { MUSICIANS }, None)
}

fn run(input: Value) -> Result<Value, String> {
    Ok(match input["operation"].as_str().unwrap_or_default() {
        "artist_bio" => match person(&input)? {
            Some((text, url, image)) => json!({"text": text, "url": url, "image": image}),
            None => Value::Null,
        },
        "artist_photo" => match person(&input)? {
            Some((_, url, Some(image))) => json!({"image": image, "url": url}),
            _ => Value::Null,
        },
        "album_info" => {
            let (artist, album) = (input_text(&input, "artist"), input_text(&input, "album"));
            let by = (!artist.is_empty() && fold(&artist) != "various artists").then_some(artist.as_str());
            match find_page(&album, ALBUMS, by)? {
                Some(key) => match article(&key)? {
                    Some((text, url)) => json!({"text": text, "url": url}),
                    None => Value::Null,
                },
                None => Value::Null,
            }
        }
        "work_info" => match work_page(&input_text(&input, "composer"), &input_text(&input, "work"), &input_text(&input, "catalogue"))? {
            Some(key) => match article(&key)? {
                Some((text, url)) => json!({"text": text, "url": url}),
                None => Value::Null,
            },
            None => Value::Null,
        },
        "series_info" => {
            // "Harry Potter (Full-Cast Edition)" is about "Harry Potter";
            // "Classic Goosebumps" about "Goosebumps".
            let name = input_text(&input, "name");
            let base = name.split(" (").next().unwrap_or(&name).trim().to_string();
            let mut tries = vec![name.clone(), base.clone()];
            if let Some(rest) = base.strip_prefix("Classic ") {
                tries.push(rest.to_string());
            }
            tries.dedup();
            let mut found = Value::Null;
            for t in tries.iter().take(3) {
                if let Some((text, url, _)) = summary(t, SERIES, None)? {
                    found = json!({"text": text, "url": url});
                    break;
                }
            }
            found
        }
        _ => return Err("Unknown Wikipedia operation".into()),
    })
}

include!("../../common/guest.rs");

#[cfg(test)]
mod tests {
    use super::covers;

    #[test]
    fn catalogue_numbers_and_ranges() {
        assert!(covers("The four Orchestral Suites, BWV 1066\u{2013}1069, are four suites by Bach", "BWV 1068"));
        assert!(!covers("The English Suites, BWV 806\u{2013}811, are a set of six suites", "BWV 1068"));
        assert!(covers("Serenade No. 13, K. 525", "K. 525"));
        assert!(!covers("Serenade, K. 5250", "K. 525"));
    }
}
