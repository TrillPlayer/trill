//! Just enough YAML to read Lyrion's preference files (`server.prefs`,
//! `plugin/*.prefs`) and Docker compose files.
//!
//! Lyrion writes its prefs with Perl's YAML::XS, which always produces block
//! style: `key: value` maps, `- item` lists (often at the same indent as
//! their key), single- or double-quoted strings, `~` for nothing, `{}` and
//! `[]` for empty collections, and anchors and aliases (`&1`, `*1`) for
//! shared values. Anything fancier (flow collections with contents, block
//! scalars) is read as a plain string or skipped: nothing the import uses
//! is written that way.

#[derive(Debug, Clone, PartialEq)]
pub enum Yaml {
    Null,
    Str(String),
    List(Vec<Yaml>),
    Map(Vec<(String, Yaml)>),
}

impl Yaml {
    pub fn get(&self, key: &str) -> &Yaml {
        match self {
            Yaml::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap_or(&Yaml::Null),
            _ => &Yaml::Null,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Yaml::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn entries(&self) -> &[(String, Yaml)] {
        match self {
            Yaml::Map(entries) => entries,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Yaml] {
        match self {
            Yaml::List(items) => items,
            _ => &[],
        }
    }

    /// A list of strings, or a single string as a list of one.
    pub fn strings(&self) -> Vec<String> {
        match self {
            Yaml::Str(s) if !s.is_empty() => vec![s.clone()],
            Yaml::List(items) => items.iter().filter_map(|i| i.str()).filter(|s| !s.is_empty()).map(str::to_string).collect(),
            _ => vec![],
        }
    }
}

struct Line<'a> {
    indent: usize,
    text: &'a str,
}

pub fn parse(text: &str) -> Yaml {
    let lines: Vec<Line> = text
        .lines()
        .map(|l| l.trim_start_matches('\u{feff}').trim_end())
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#') && *l != "---" && *l != "...")
        .map(|l| {
            let text = l.trim_start();
            Line { indent: l.len() - text.len(), text }
        })
        .collect();
    let mut i = 0;
    let indent = lines.first().map_or(0, |l| l.indent);
    block(&lines, &mut i, indent)
}

fn is_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

/// The block that starts at line `i`, whose lines are at `indent`.
fn block(lines: &[Line], i: &mut usize, indent: usize) -> Yaml {
    if *i < lines.len() && is_item(lines[*i].text) {
        list(lines, i, indent)
    } else {
        map(lines, i, indent, None)
    }
}

fn list(lines: &[Line], i: &mut usize, indent: usize) -> Yaml {
    let mut items = vec![];
    while *i < lines.len() && lines[*i].indent == indent && is_item(lines[*i].text) {
        let rest = lines[*i].text[1..].trim_start();
        let inner = indent + (lines[*i].text.len() - rest.len());
        if rest.is_empty() || rest.starts_with('&') && !rest.contains(' ') {
            *i += 1;
            items.push(nested(lines, i, indent, true));
        } else if let Some((key, value)) = split_key(rest) {
            // "- key: value" starts a map whose other keys line up with `key`.
            *i += 1;
            items.push(map(lines, i, inner, Some((key, value))));
        } else {
            *i += 1;
            items.push(scalar(rest));
        }
    }
    Yaml::List(items)
}

fn map(lines: &[Line], i: &mut usize, indent: usize, first: Option<(String, &str)>) -> Yaml {
    let mut entries = vec![];
    let mut pending = first;
    loop {
        let (key, value) = match pending.take() {
            Some(kv) => kv,
            None => {
                if *i >= lines.len() || lines[*i].indent != indent || is_item(lines[*i].text) {
                    break;
                }
                let Some(kv) = split_key(lines[*i].text) else {
                    *i += 1; // not something we understand: skip it
                    continue;
                };
                *i += 1;
                kv
            }
        };
        let value = value.trim();
        let v = if value.is_empty() || value.starts_with('&') && !value.contains(' ') {
            nested(lines, i, indent, false)
        } else {
            scalar(value)
        };
        entries.push((key, v));
    }
    // Lines indented further than this map that nobody claimed.
    while *i < lines.len() && lines[*i].indent > indent {
        *i += 1;
    }
    Yaml::Map(entries)
}

/// The value under a `key:` (or `-`) with nothing after it.
fn nested(lines: &[Line], i: &mut usize, indent: usize, in_list: bool) -> Yaml {
    match lines.get(*i) {
        Some(l) if l.indent > indent => block(lines, i, l.indent),
        // YAML::XS puts a map's list at the key's own indent.
        Some(l) if !in_list && l.indent == indent && is_item(l.text) => list(lines, i, indent),
        _ => Yaml::Null,
    }
}

/// `key: value` or `key:`. Keys may themselves hold colons (Lyrion's
/// `_client:00:04:20:12:9b:c9:`), so split at the first ": ", else the last ':'.
fn split_key(text: &str) -> Option<(String, &str)> {
    // A quoted key ends at its closing quote; a quoted scalar has no key.
    let skip = match text.chars().next() {
        Some(q @ ('\'' | '"')) => match text[1..].find(q) {
            Some(end) if text[end + 2..].starts_with(':') => end + 2,
            _ => return None,
        },
        _ => 0,
    };
    let (key, value) = if let Some(at) = text[skip..].find(": ").map(|at| at + skip) {
        (&text[..at], &text[at + 2..])
    } else if let Some(key) = text.strip_suffix(':') {
        (key, "")
    } else {
        return None;
    };
    let key = match scalar(key) {
        Yaml::Str(s) => s,
        _ => key.to_string(),
    };
    Some((key, value))
}

fn scalar(text: &str) -> Yaml {
    let text = text.trim();
    // An anchor before a value: "&1 something".
    let text = match text.strip_prefix('&') {
        Some(rest) => rest.split_once(' ').map_or("", |(_, v)| v.trim()),
        None => text,
    };
    match text {
        "~" | "null" | "" => Yaml::Null,
        "{}" => Yaml::Map(vec![]),
        "[]" => Yaml::List(vec![]),
        _ if text.starts_with('*') => Yaml::Null, // an alias: nothing the import needs
        _ if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') => {
            Yaml::Str(text[1..text.len() - 1].replace("''", "'"))
        }
        _ if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') => Yaml::Str(unescape(&text[1..text.len() - 1])),
        _ => Yaml::Str(text.to_string()),
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFS: &str = "---
_client:00:04:20:12:9b:c9:
  _version: 14
  activeFont:
  - light
  - standard
  apps: &1
    podcast:
      enabled: 1
  playername: Back room
  presets:
  - URL: http://example.com/a
    server: ~
    text: 'Radio ''A'''
    type: audio
  - URL: file:///music/b.mp3
    text: \"B \\u00e9\"
    type: audio
  syncgroupid: 435193930
_client:00:04:20:16:da:9e:
  apps: *1
  playername: Kitchen
  volume: 38
mediadirs:
- /media/steve/music
- /media/steve/audiobooks
customArtSpecs: {}
server_uuid: 5200ace2-67b6-4d25-848d-94a4227b55ed
";

    #[test]
    fn reads_lyrion_prefs() {
        let y = parse(PREFS);
        let back = y.get("_client:00:04:20:12:9b:c9");
        assert_eq!(back.get("playername").str(), Some("Back room"));
        assert_eq!(back.get("activeFont").strings(), vec!["light", "standard"]);
        assert_eq!(back.get("apps").get("podcast").get("enabled").str(), Some("1"));
        let presets = back.get("presets").items();
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].get("text").str(), Some("Radio 'A'"));
        assert_eq!(presets[0].get("server"), &Yaml::Null);
        assert_eq!(presets[1].get("text").str(), Some("B é"));
        assert_eq!(back.get("syncgroupid").str(), Some("435193930"));
        let kitchen = y.get("_client:00:04:20:16:da:9e");
        assert_eq!(kitchen.get("playername").str(), Some("Kitchen"));
        assert_eq!(kitchen.get("volume").str(), Some("38"));
        assert_eq!(y.get("mediadirs").strings(), vec!["/media/steve/music", "/media/steve/audiobooks"]);
        assert_eq!(y.get("customArtSpecs"), &Yaml::Map(vec![]));
        assert_eq!(y.get("server_uuid").str(), Some("5200ace2-67b6-4d25-848d-94a4227b55ed"));
    }

    #[test]
    fn reads_compose_volumes() {
        let y = parse("version: '3'\nservices:\n  lms:\n    image: lmscommunity/logitechmediaserver\n    volumes:\n      - /home/squeezebox:/config:rw\n      - /data/music:/media/steve/music:ro\n    ports:\n      - 9000:9000/tcp\n");
        let lms = y.get("services").get("lms");
        assert_eq!(lms.get("volumes").strings(), vec!["/home/squeezebox:/config:rw", "/data/music:/media/steve/music:ro"]);
        assert_eq!(lms.get("ports").strings(), vec!["9000:9000/tcp"]);
    }
}
