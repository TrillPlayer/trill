//! Kodi-style `artist.nfo` and `album.nfo` sidecars: what Trill learns about
//! an artist or album (introductions, genres) kept next to the music, where
//! Kodi, Jellyfin and Emby can read it too, and where it survives a rebuilt
//! database.
//!
//! An NFO Trill didn't write is only ever read. One Trill wrote is marked
//! with a `<trill>` element, which also records where each piece came from
//! and how the album was imported (its original file names), so a wonky
//! rename can be undone by hand. Other players ignore that element.

use std::path::{Path, PathBuf};

/// Where one piece of information came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    /// The NFO element it fills: "biography", "review", "genre".
    pub field: String,
    /// The data provider ("Wikipedia") or "tags".
    pub from: String,
    pub url: String,
    /// RFC 3339.
    pub fetched: String,
}

/// One import of files into this folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Import {
    /// RFC 3339.
    pub at: String,
    /// The folder or download it came from.
    pub from: String,
    /// What was done ("imported", "renamed", "tags written").
    pub how: String,
    pub note: String,
    /// (original path, path in the library) for each file.
    pub files: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default)]
pub struct Nfo {
    /// "artist" or "album".
    pub root: String,
    /// Simple children in order: ("biography", text), ("genre", "Pop"), …
    /// Elements with children of their own (Kodi's `<thumb>` lists, album
    /// tracks) are kept as raw XML in `other`.
    pub fields: Vec<(String, String)>,
    other: Vec<String>,
    /// Written by Trill (has a `<trill>` element).
    pub ours: bool,
    pub sources: Vec<Source>,
    pub imports: Vec<Import>,
}

pub const ARTIST: &str = "artist.nfo";
pub const ALBUM: &str = "album.nfo";

impl Nfo {
    pub fn new(root: &str) -> Self {
        Self { root: root.into(), ours: true, ..Default::default() }
    }

    pub fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Option<Self> {
        // Kodi accepts an NFO that is a URL after the XML; only the XML matters.
        let end = text.rfind('>').map(|i| i + 1).unwrap_or(text.len());
        let doc = roxmltree::Document::parse(&text[..end]).ok()?;
        let root = doc.root_element();
        let mut nfo = Nfo { root: root.tag_name().name().to_string(), ..Default::default() };
        for child in root.children().filter(|c| c.is_element()) {
            let name = child.tag_name().name();
            if name == "trill" {
                nfo.ours = true;
                for item in child.children().filter(|c| c.is_element()) {
                    let attr = |k: &str| item.attribute(k).unwrap_or_default().to_string();
                    match item.tag_name().name() {
                        "source" => nfo.sources.push(Source { field: attr("field"), from: attr("from"), url: attr("url"), fetched: attr("fetched") }),
                        "imported" => nfo.imports.push(Import {
                            at: attr("at"), from: attr("from"), how: attr("how"), note: attr("note"),
                            files: item.children().filter(|f| f.has_tag_name("file"))
                                .map(|f| (f.attribute("from").unwrap_or_default().to_string(), f.attribute("to").unwrap_or_default().to_string()))
                                .collect(),
                        }),
                        _ => {}
                    }
                }
            } else if child.children().any(|c| c.is_element()) {
                nfo.other.push(text[child.range()].to_string());
            } else {
                nfo.fields.push((name.to_string(), child.text().unwrap_or_default().trim().to_string()));
            }
        }
        Some(nfo)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.as_str())
    }

    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.fields.iter().filter(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.as_str()).collect()
    }

    /// Replace every `name` element with these values (where the first was).
    pub fn set_all(&mut self, name: &str, values: &[String]) {
        let at = self.fields.iter().position(|(k, _)| k == name).unwrap_or(self.fields.len());
        self.fields.retain(|(k, _)| k != name);
        let at = at.min(self.fields.len());
        for (i, v) in values.iter().enumerate() {
            self.fields.insert(at + i, (name.to_string(), v.clone()));
        }
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.set_all(name, &[value.to_string()]);
    }

    pub fn source(&self, field: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.field == field)
    }

    pub fn set_source(&mut self, source: Source) {
        self.sources.retain(|s| s.field != source.field);
        self.sources.push(source);
    }

    pub fn to_xml(&self) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
        out.push_str(&format!("<{}>\n", self.root));
        for (k, v) in &self.fields {
            out.push_str(&format!("  <{k}>{}</{k}>\n", esc(v)));
        }
        for raw in &self.other {
            out.push_str(&format!("  {raw}\n"));
        }
        out.push_str("  <trill note=\"Written by Trill. Other players ignore this part.\">\n");
        for s in &self.sources {
            out.push_str(&format!("    <source field=\"{}\" from=\"{}\" url=\"{}\" fetched=\"{}\"/>\n", esc(&s.field), esc(&s.from), esc(&s.url), esc(&s.fetched)));
        }
        for i in &self.imports {
            out.push_str(&format!("    <imported at=\"{}\" from=\"{}\" how=\"{}\" note=\"{}\">\n", esc(&i.at), esc(&i.from), esc(&i.how), esc(&i.note)));
            for (from, to) in &i.files {
                out.push_str(&format!("      <file from=\"{}\" to=\"{}\"/>\n", esc(from), esc(to)));
            }
            out.push_str("    </imported>\n");
        }
        out.push_str("  </trill>\n");
        out.push_str(&format!("</{}>\n", self.root));
        out
    }

    /// Save, unless the file there now isn't Trill's (that is only read).
    pub fn write(&self, path: &Path) -> std::io::Result<bool> {
        if path.exists() && !Self::read(path).is_some_and(|n| n.ours) {
            return Ok(false);
        }
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = path.with_extension(format!("nfo.{}-{}.tmp", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::write(&tmp, self.to_xml())?;
        std::fs::rename(&tmp, path)?;
        Ok(true)
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Load the NFO at `path` to change it: Trill's own, or a new one if there
/// is none. `None` when someone else's NFO is there (it is never changed).
pub fn editable(path: &Path, root: &str) -> Option<Nfo> {
    if !path.exists() {
        return Some(Nfo::new(root));
    }
    Nfo::read(path).filter(|n| n.ours)
}

/// Where an import's history goes when the album already has someone
/// else's `album.nfo`.
pub const PROVENANCE: &str = "trill-imported.xml";

/// Record an import in the album folder: in `album.nfo` when it is Trill's
/// (or there is none), else in `trill-imported.xml` beside it.
pub fn record_import(dir: &Path, import: Import) -> std::io::Result<PathBuf> {
    let album = dir.join(ALBUM);
    let (path, mut nfo) = match editable(&album, "album") {
        Some(nfo) => (album, nfo),
        None => {
            let side = dir.join(PROVENANCE);
            let nfo = Nfo::read(&side).unwrap_or_else(|| Nfo::new("trillimport"));
            (side, nfo)
        }
    };
    nfo.imports.push(import);
    nfo.write(&path)?;
    Ok(path)
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_kodi_fields() {
        let kodi = r#"<?xml version="1.0" encoding="UTF-8"?>
<album><title>Arrival</title><genre>Pop</genre><genre>Disco</genre><review>A &amp; B</review>
<track><position>1</position><title>When I Kissed the Teacher</title></track></album>"#;
        let mut nfo = Nfo::parse(kodi).unwrap();
        assert!(!nfo.ours);
        assert_eq!(nfo.get_all("genre"), ["Pop", "Disco"]);
        assert_eq!(nfo.get("review"), Some("A & B"));
        nfo.set_all("genre", &["Europop".into()]);
        nfo.imports.push(Import { at: "2026-12-07T10:00:00Z".into(), from: "/inbox/x".into(), how: "imported".into(), note: String::new(),
            files: vec![("/inbox/x/01 a.mp3".into(), "/music/A/01 A.mp3".into())] });
        let again = Nfo::parse(&nfo.to_xml()).unwrap();
        assert!(again.ours);
        assert_eq!(again.get_all("genre"), ["Europop"]);
        assert_eq!(again.imports[0].files[0].0, "/inbox/x/01 a.mp3");
        assert!(again.to_xml().contains("<track><position>1</position>"));
    }
}
