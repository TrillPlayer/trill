//! Public catalogue lookup. A listening-age rating requires an explicit age
//! recommendation, even when the catalogue identifies the book confidently.

use super::{Kind, Metadata, media::Inspected};
use crate::library::fold;
use serde_json::Value;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep_until};

pub(super) struct Catalogue {
    client: reqwest::Client,
    next_request: Mutex<Instant>,
}

impl Catalogue {
    pub(super) fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(crate::USER_AGENT)
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("intake catalogue client");
        Self {
            client,
            next_request: Mutex::new(Instant::now()),
        }
    }

    async fn search(&self, kind: Kind, term: &str) -> Result<Vec<Metadata>, String> {
        let mut next = self.next_request.lock().await;
        sleep_until(*next).await;
        *next = Instant::now() + Duration::from_secs(4);
        drop(next);
        let (media, entity) = if kind == Kind::Audiobook {
            ("audiobook", "audiobook")
        } else {
            ("music", "album")
        };
        let mut response = self
            .client
            .get("https://itunes.apple.com/search")
            .query(&[
                ("term", term),
                ("media", media),
                ("entity", entity),
                ("country", "GB"),
                ("limit", "12"),
            ])
            .send()
            .await
            .map_err(|_| "The Apple catalogue could not be reached")?
            .error_for_status()
            .map_err(|_| "The Apple catalogue did not accept the lookup")?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "The catalogue lookup did not finish")?
        {
            if bytes.len() + chunk.len() > 512 * 1024 {
                return Err("The catalogue response was too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes)
            .map_err(|_| "The catalogue returned an unreadable response")?;
        let results = body["results"]
            .as_array()
            .ok_or("The catalogue returned no results list")?;
        Ok(results
            .iter()
            .filter_map(|item| from_catalogue(kind, item))
            .collect())
    }

    pub(super) async fn enrich(&self, kind: Kind, inspected: &mut Inspected) {
        let book = kind == Kind::Audiobook;
        let metadata = &mut inspected.metadata;
        let verified_local = inspected.tagged_identity
            && if book {
                metadata.minimum_age.is_some() && !metadata.synopsis.is_empty()
            } else {
                metadata.year.is_some()
            };
        if !verified_local && !metadata.title.is_empty() {
            let term = format!("{} {}", metadata.title, metadata.artist);
            match self.search(kind, &term).await {
                Ok(mut candidates) => {
                    let exact = |candidate: &Metadata| {
                        !metadata.artist.trim().is_empty()
                            && fold(&candidate.title) == fold(&metadata.title)
                            && fold(&candidate.artist) == fold(&metadata.artist)
                    };
                    candidates.sort_by_key(|candidate| !exact(candidate));
                    let matches: Vec<_> = candidates
                        .iter()
                        .filter(|candidate| exact(candidate))
                        .collect();
                    match matches.as_slice() {
                        [edition] => {
                            metadata.title = edition.title.clone();
                            metadata.artist = edition.artist.clone();
                            if metadata.year.is_none() {
                                metadata.year = edition.year;
                            }
                            if metadata.narrator.is_empty() {
                                metadata.narrator = edition.narrator.clone();
                            }
                            if metadata.synopsis.is_empty() {
                                metadata.synopsis = edition.synopsis.clone();
                            }
                            if metadata.minimum_age.is_some()
                                && edition.minimum_age.is_some()
                                && metadata.minimum_age != edition.minimum_age
                            {
                                inspected.issues.push(
                                    "The supplied age and the catalogue’s recommended age differ."
                                        .into(),
                                );
                            }
                            if metadata.minimum_age.is_none() {
                                metadata.minimum_age = edition.minimum_age;
                                metadata.source = edition.source.clone();
                                metadata.source_url = edition.source_url.clone();
                            }
                        }
                        [] if !inspected.tagged_identity => inspected.issues.push(
                            "No catalogue result verified both the title and creator.".into(),
                        ),
                        [_, _, ..]
                            if !inspected.tagged_identity
                                || (book && metadata.minimum_age.is_none()) =>
                        {
                            inspected.issues.push(
                                "Several catalogue editions match. Check the correct edition."
                                    .into(),
                            );
                        }
                        _ => {}
                    }
                    inspected.candidates = candidates.into_iter().take(6).collect();
                }
                Err(issue)
                    if !inspected.tagged_identity || (book && metadata.minimum_age.is_none()) =>
                {
                    inspected.issues.push(issue)
                }
                Err(_) => {}
            }
        }
        if metadata.title.trim().is_empty() || metadata.artist.trim().is_empty() {
            inspected.issues.push("Enter the title and creator.".into());
        }
        if book && metadata.minimum_age.is_none() {
            inspected.issues.push("No reliable minimum listening age found. Choose an age or explicitly import it unrated.".into());
        }
    }
}

fn from_catalogue(kind: Kind, item: &Value) -> Option<Metadata> {
    let title = text(item, "collectionName");
    let artist = text(item, "artistName");
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let year = item["releaseDate"]
        .as_str()
        .and_then(|s| s.get(..4))
        .and_then(|s| s.parse().ok())
        .filter(|y| (1000..=2199).contains(y));
    let book = kind == Kind::Audiobook;
    let description = if book {
        description(item["description"].as_str().unwrap_or_default())
    } else {
        String::new()
    };
    let source_url = https_url(
        item["collectionViewUrl"]
            .as_str()
            .or_else(|| item["trackViewUrl"].as_str())
            .unwrap_or_default(),
    );
    // Only a source link and an explicit publisher recommendation can supply
    // an age. Neither popularity nor a clean/explicit flag is an age grade.
    let minimum_age = source_url
        .as_ref()
        .and_then(|_| publisher_age(&description));
    Some(Metadata {
        title,
        artist,
        year,
        narrator: text(item, "narratorName"),
        series: String::new(),
        series_part: None,
        synopsis: description,
        minimum_age,
        source: if book {
            "Apple audiobook catalogue".into()
        } else {
            "Apple music catalogue".into()
        },
        source_url,
    })
}

pub(super) fn https_url(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    (url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn text(item: &Value, key: &str) -> String {
    item[key].as_str().unwrap_or_default().trim().to_owned()
}

fn description(html: &str) -> String {
    html.replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n")
        .replace("</p>", "\n")
        .lines()
        .map(crate::toplists::strip_tags)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&ndash;", "–")
        .replace("&nbsp;", " ")
}

fn publisher_age(description: &str) -> Option<u8> {
    let ages: Vec<_> = description
        .lines()
        .filter_map(|line| {
            let line = line.trim().to_lowercase();
            let range = line
                .strip_prefix("recommended for ages ")
                .or_else(|| line.strip_prefix("ages "))?;
            let digits = range.chars().take_while(char::is_ascii_digit).count();
            let age: u8 = range[..digits].parse().ok()?;
            let range = range[digits..].trim().trim_end_matches('.').trim_end();
            let valid = range == "+"
                || range == "and up"
                || range
                    .strip_prefix(['-', '–', '—'])
                    .and_then(|s| s.trim().parse::<u8>().ok())
                    .is_some_and(|end| end >= age);
            (valid && age <= 18).then_some(age)
        })
        .collect();
    ages.first()
        .copied()
        .filter(|age| ages.iter().all(|a| a == age))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_requires_an_explicit_recommendation() {
        assert_eq!(
            publisher_age("A book by A. Reader\nRecommended for ages 8–12."),
            Some(8)
        );
        assert_eq!(publisher_age("Ages 14+"), Some(14));
        assert_eq!(publisher_age("Ages 12 and up."), Some(12));
        assert_eq!(publisher_age("Ages 1–5 pass in another city"), None);
        assert_eq!(
            publisher_age("The hero is 11. Rated five stars. Explicit."),
            None
        );
        assert_eq!(publisher_age("Ages 5–9\nRecommended for ages 12+"), None);
    }
}
