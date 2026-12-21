//! Each composer's essential works (`essentials.txt`), and which of them a
//! library has, for recommending what to hear next.

use super::parse::{self, find_composer};
use crate::library::fold;
use std::sync::OnceLock;

pub struct Essential {
    /// Index into the built-in composer list.
    pub composer: usize,
    pub title: &'static str,
    pub catalogue: Option<&'static str>,
    /// The form, as `parse::FORMS` names it.
    pub form: Option<&'static str>,
    /// Work keys of the title and the other titles it goes by.
    keys: Vec<String>,
    /// A catalogue mark and number range that names this work alone.
    numbers: Option<(String, u32, u32)>,
}

pub fn list() -> &'static [Essential] {
    static L: OnceLock<Vec<Essential>> = OnceLock::new();
    L.get_or_init(|| {
        include_str!("essentials.txt").lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|line| {
            let f: Vec<&'static str> = line.split('|').collect();
            let composer = find_composer(f.first()?, false)?;
            let title = *f.get(1)?;
            let catalogue = f.get(2).map(|c| c.trim()).filter(|c| !c.is_empty());
            let keys = std::iter::once(title).chain(f.get(3).into_iter().flat_map(|a| a.split(';')))
                .map(|t| parse::work_key(t.trim())).filter(|k| !k.is_empty()).collect();
            let form = f.get(4).map(|f| f.trim()).filter(|f| !f.is_empty())
                .and_then(|f| parse::FORMS.iter().find(|(n, _)| *n == f).map(|(n, _)| *n)).or_else(|| parse::form(title));
            Some(Essential { composer, title, catalogue, form, keys, numbers: catalogue.and_then(numbers) })
        }).collect()
    })
}

/// "BWV 1046-1051" -> ("bwv", 1046, 1051); "K. 525" -> ("k", 525, 525).
/// Not for opus numbers with a number within ("Op. 27 No. 2"), which
/// share the opus with other works, nor for marks like "Hob. XXI:2".
fn numbers(cat: &str) -> Option<(String, u32, u32)> {
    let at = cat.find(|c: char| c.is_ascii_digit())?;
    let mark = mark(&cat[..at])?;
    let rest = cat[at..].trim();
    let (lo, hi) = rest.split_once(['-', '–']).unwrap_or((rest, rest));
    Some((mark, lo.trim().parse().ok()?, hi.trim().parse().ok()?))
}

fn mark(s: &str) -> Option<String> {
    let m = fold(s).replace(' ', "");
    let m = if m == "kv" { "k".to_string() } else { m };
    (!m.is_empty() && m.chars().all(|c| c.is_ascii_alphabetic())).then_some(m)
}

impl Essential {
    /// Whether a library work (by this composer) is this one.
    pub fn matches(&self, title: &str, catalogue: Option<&str>) -> bool {
        if let (Some((m, lo, hi)), Some(cat)) = (&self.numbers, catalogue.or(parse::catalogue(title).as_deref()).map(str::to_string)) {
            let at = cat.find(|c: char| c.is_ascii_digit());
            if let Some(at) = at
                && mark(&cat[..at]).as_ref() == Some(m)
            {
                let n: String = cat[at..].chars().take_while(|c| c.is_ascii_digit()).collect();
                if n.parse::<u32>().is_ok_and(|n| (*lo..=*hi).contains(&n)) {
                    return true;
                }
            }
        }
        let key = parse::work_key(title);
        !key.is_empty() && self.keys.iter().any(|k| key == *k || key.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with(' ')))
    }
}

/// The essential work an album is named after: "Handel's Messiah
/// Complete" is Handel's Messiah. The work's name must stand as whole words.
pub fn named_in_album(composer: usize, album: &str) -> Option<usize> {
    let album = format!(" {} ", parse::work_key(album));
    list().iter().position(|e| e.composer == composer
        && e.keys.iter().any(|k| k.len() >= 4 && album.contains(&format!(" {k} "))))
}

/// The essential work a library work is, if any.
pub fn find(composer: usize, title: &str, catalogue: Option<&str>) -> Option<usize> {
    list().iter().position(|e| e.composer == composer && e.matches(title, catalogue))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(composer: &str, title: &str, cat: Option<&str>) -> Option<&'static str> {
        find(find_composer(composer, true)?, title, cat).map(|i| list()[i].title)
    }

    #[test]
    fn every_line_names_a_known_composer() {
        let lines = include_str!("essentials.txt").lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).count();
        assert_eq!(list().len(), lines);
        let unknown: Vec<_> = list().iter().filter(|e| e.form.is_none()).map(|e| e.title).collect();
        assert!(unknown.is_empty(), "no form: {unknown:?}");
    }

    #[test]
    fn matches_library_titles() {
        assert_eq!(of("Beethoven", "Symphony No.5 In C Minor, Op.67", Some("Op. 67")), Some("Symphony No. 5 in C minor"));
        assert_eq!(of("Beethoven", "Symphony 9", None), Some("Symphony No. 9 in D minor \"Choral\""));
        assert_eq!(of("Beethoven", "Moonlight Sonata", None), Some("Piano Sonata No. 14 in C-sharp minor \"Moonlight\""));
        assert_eq!(of("Beethoven", "Piano Sonata No. 14 in C-sharp minor", Some("Op. 27")), Some("Piano Sonata No. 14 in C-sharp minor \"Moonlight\""));
        assert_eq!(of("Beethoven", "Piano Sonata No. 13", Some("Op. 27")), None);
        assert_eq!(of("Bach", "Brandenburg Concerto No. 3 in G major", Some("BWV 1048")), Some("Brandenburg Concertos"));
        assert_eq!(of("Bach", "Suite No. 3", Some("BWV 1068")), Some("Orchestral Suite No. 3 in D major"));
        assert_eq!(of("Mozart", "Serenade in G", Some("K. 525")), Some("Eine kleine Nachtmusik"));
        assert_eq!(of("Glass", "Glassworks", None), Some("Glassworks"));
        assert_eq!(of("Glass", "Metamorphosis One", None), Some("Metamorphosis"));
        assert_eq!(of("Chopin", "Nocturne No. 2 in E-flat major", Some("Op. 9")), Some("Nocturnes"));
        assert_eq!(of("Glass", "Naqoyqatsi", None), None);
        assert_eq!(of("Beethoven", "Symphony No. 1", None), None);
    }
}
