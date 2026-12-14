//! Per-field suggestions. A guessed name is never fed back as evidence.
use super::{Server, jobs::Policy, models, provider};
use crate::library::{analysis::Analysis, scan::RawTrack, tagedit::TagChanges};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Patch {
    /// Only scanner-created jobs have permission to publish on completion.
    pub auto_import: bool,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track: Option<u16>,
    pub disc: Option<u16>,
    pub genre: Option<String>,
    pub analysis: Option<Analysis>,
    pub evidence: Vec<String>,
    pub review: bool,
    pub before: Vec<String>,
    pub suggestion: Option<String>,
    pub position: Option<(String, u16, u16)>,
    pub recording: Option<String>,
}
impl Patch {
    /// Apply only enabled categories. A catalogue warning about a credit
    /// does not invalidate the independent audio measurements.
    pub fn for_import(&mut self, policy: &Policy) {
        if !policy.incoming || !policy.repair {
            self.title = None;
            self.artist = None;
            self.album = None;
            self.track = None;
            self.disc = None;
            self.position = None;
        }
        if !policy.incoming || !policy.analysis || !policy.mtg {
            self.analysis = None;
        }
        if policy.incoming && policy.genres {
            if self.genre.is_none() {
                self.genre = self.suggestion.take();
            }
        } else {
            self.genre = None;
        }
        self.suggestion = None;
        self.review = false;
    }
    pub fn empty(&self) -> bool {
        self.title.is_none()
            && self.artist.is_none()
            && self.album.is_none()
            && self.track.is_none()
            && self.disc.is_none()
            && self.genre.is_none()
            && self.analysis.is_none()
    }
    pub fn tags(&self) -> TagChanges {
        TagChanges {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            track: self.track.map(u32::from),
            disc: self.disc.map(u32::from),
            genre: self.genre.clone(),
            ..Default::default()
        }
    }
    pub fn apply(&self, r: &mut RawTrack) {
        if let Some(t) = &self.title {
            r.title = t.clone();
        }
        if let Some(t) = &self.artist {
            r.artists = t.split(';').map(|s| s.trim().to_owned()).collect();
        }
        if let Some(t) = &self.album {
            r.album = t.clone();
        }
        if let Some(t) = self.track {
            r.track_no = t;
        }
        if let Some(t) = self.disc {
            r.disc = t;
        }
        if let Some(t) = &self.genre {
            r.genres = t.split(';').map(|s| s.trim().to_string()).collect();
        }
        if let Some(t) = &self.analysis {
            r.analysis = t.clone();
        }
    }
}
pub fn new_id() -> String {
    let mut hex = crate::security::random_hex(16);
    hex.replace_range(12..13, "4");
    let variant = format!("{:x}", 8 + fastrand::u8(0..4));
    hex.replace_range(16..17, &variant);
    for pos in [20, 16, 12, 8] {
        hex.insert(pos, '-')
    }
    hex
}
fn numeric_prefix(path: &Path) -> Option<u16> {
    let name = path.file_stem()?.to_str()?;
    let (n, tail) = name.split_at(name.bytes().take_while(u8::is_ascii_digit).count());
    if n.len() > 3 || !tail.starts_with([' ', '.', '-', '_']) {
        return None;
    }
    n.parse().ok().filter(|n| *n > 0)
}
fn classify(raw: &RawTrack, x: Value, p: &mut Patch, policy: &Policy) {
    let mut analysis: Analysis = serde_json::from_value(x.clone()).unwrap_or_default();
    analysis.uuid = Some(raw.analysis.uuid.clone().unwrap_or_else(new_id));
    analysis.audio_hash = raw.analysis.audio_hash.clone();
    analysis.bpm = raw.analysis.bpm;
    analysis.moods = raw.analysis.moods.clone();
    if analysis.moods.is_empty() {
        for pair in x["mtg_jamendo_moodtheme"]
            .as_array()
            .into_iter()
            .flatten()
            .take(3)
        {
            if pair[1].as_f64().unwrap_or(0.) >= 0.25
                && let Some(name) = pair[0].as_str()
            {
                analysis.moods.push(name.to_owned());
            }
        }
    }
    if policy.genres && p.genre.is_none() {
        let best = &x["mtg_jamendo_genre"][0];
        if let (Some(name), Some(prob)) = (best[0].as_str(), best[1].as_f64())
            && prob > 0.40
        {
            let name = canonical(name);
            if raw.genres.is_empty() {
                p.genre = Some(name);
                p.evidence.push(format!("Jamendo genre score {prob:.2}"));
            } else if !raw.genres.iter().any(|g| g.eq_ignore_ascii_case(&name)) && prob > 0.70 {
                p.suggestion = Some(name);
                p.evidence
                    .push(format!("Alternative genre from audio ({prob:.2})"));
            }
        }
    }
    p.analysis = Some(analysis);
    p.evidence.push("MTG audio analysis".into());
}
pub(super) fn canonical(s: &str) -> String {
    s.split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}
pub(super) async fn plan(
    server: &Server,
    raw: &RawTrack,
    policy: &Policy,
    id: Option<u32>,
    mut patch: Patch,
) -> (Patch, Option<i64>) {
    patch.before = raw.genres.clone();
    if policy.repair
        && raw.track_no == 0
        && let Some(n) = numeric_prefix(&raw.path)
    {
        patch.track = Some(n);
        patch.review = true;
        patch
            .evidence
            .push("Filename number needs confirmation".into());
    }
    let mut deferred = None;
    if policy.fingerprints
        && policy.repair
        && (raw.title.is_empty() || raw.artists.is_empty())
        && raw.recording_id.is_none()
    {
        let result = match id {
            Some(id) => super::identify::lookup(server, id).await,
            None => super::identify::lookup_path(server, &raw.path).await,
        };
        match result {
            Ok(data) => {
                if let Some([one]) = data["matches"].as_array().map(Vec::as_slice)
                    && one["score"].as_f64().unwrap_or(0.) >= 0.90
                {
                    patch.recording = one["id"].as_str().map(str::to_owned);
                    if raw.title.is_empty() {
                        patch.title = one["title"].as_str().map(str::to_owned);
                    }
                    if raw.artists.is_empty() {
                        patch.artist = one["artist"].as_str().map(str::to_owned);
                    }
                    patch.review = true;
                    patch.evidence.push("Confirm AcoustID credit".into());
                } else {
                    patch.evidence.push("No unique fingerprint match".into());
                    patch.review = true;
                }
            }
            Err(e) => {
                if e.contains("busy") || e.contains("shortly") || e.contains("unavailable") {
                    deferred = Some(chrono::Utc::now().timestamp() + 60);
                }
                patch.evidence.push(e);
                patch.review = true;
            }
        }
    }
    if policy.musicbrainz && ((policy.genres && policy.mb_genres) || policy.repair) {
        match provider::enrich(server, raw, policy, &mut patch).await {
            Ok(()) => {}
            Err(provider::Failure::Wait(t)) => deferred = Some(t),
            Err(provider::Failure::Error(e)) => {
                patch.review = true;
                patch.evidence.push(e);
            }
        }
    }
    if policy.analysis
        && policy.mtg
        && patch.analysis.is_none()
        && (raw.analysis.energy.is_none()
            || raw.analysis.model.is_none()
            || (policy.genres && raw.genres.is_empty() && patch.genre.is_none()))
    {
        match tokio::time::timeout(
            std::time::Duration::from_secs(90),
            models::analyse(server, &raw.path, raw.duration_ms),
        )
        .await
        {
            Ok(Ok(v)) => classify(raw, v, &mut patch, policy),
            other => {
                patch.review = true;
                patch.evidence.push(match other {
                    Ok(Err(e)) => e.to_string(),
                    _ => "Analysis timed out".into(),
                });
            }
        }
    }
    if policy.repair
        && (raw.title.is_empty() && patch.title.is_none()
            || raw.artists.is_empty() && patch.artist.is_none())
    {
        patch.review = true;
        patch
            .evidence
            .push("Unidentified recording. Use Identify by audio.".into());
    }
    (patch, deferred)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_respect_category_switches_and_keep_independent_results() {
        let mut p = Patch {
            review: true,
            suggestion: Some("Jazz".into()),
            track: Some(4),
            analysis: Some(Default::default()),
            ..Default::default()
        };
        let mut q = p.clone();
        let mut policy = Policy {
            incoming: true,
            mtg: true,
            analysis: true,
            repair: false,
            ..Default::default()
        };
        p.for_import(&policy);
        assert!(p.analysis.is_some() && p.genre.is_none() && p.track.is_none() && !p.review);
        policy.genres = true;
        policy.analysis = false;
        q.for_import(&policy);
        assert_eq!(q.genre.as_deref(), Some("Jazz"));
        assert!(q.analysis.is_none());
        policy.incoming = false;
        q.for_import(&policy);
        assert!(q.empty());
    }
    #[test]
    fn prefix_is_only_a_hint() {
        assert_eq!(numeric_prefix(Path::new("02 - Song.mp3")), Some(2));
        assert_eq!(numeric_prefix(Path::new("1999.flac")), None);
        assert_eq!(numeric_prefix(Path::new("2Pac.mp3")), None);
    }
    #[test]
    fn analysis_does_not_imply_genre_permission() {
        let mut p = Patch::default();
        classify(
            &Default::default(),
            serde_json::json!({"mtg_jamendo_genre":[["metal",0.99]],"energy":0.8}),
            &mut p,
            &Policy::default(),
        );
        assert!(p.genre.is_none());
        assert_eq!(p.analysis.unwrap().uuid.unwrap().len(), 36);
    }
}
