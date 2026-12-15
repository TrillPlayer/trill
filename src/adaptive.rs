//! Fetch clear audio over the same restricted HTTP client as direct radio.
//! Only the parent sees URLs. The decoder child receives bytes over a pipe.
use crate::outbound;
use reqwest::{Client, Url};
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub fn is_manifest(url: &str) -> bool {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".mpd")
}

async fn request(client: &Client, url: &Url) -> Result<reqwest::Response, String> {
    let res = client
        .get(outbound::url(url.as_str())?)
        .send()
        .await
        .map_err(|_| "Audio request failed")?;
    if !res.status().is_success() {
        return Err(format!("Audio request returned {}", res.status()));
    }
    Ok(res)
}

/// Which of an HLS stream's renditions to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Want {
    /// The most the player's connection should carry, in kbit/s (0: no limit).
    pub max_kbps: u32,
    /// The player decodes AAC itself: prefer renditions it can take as they
    /// come (`he`: HE-AAC too, not just AAC-LC).
    pub aac: bool,
    pub he: bool,
}

impl Want {
    /// Can the player take a rendition with these RFC 6381 codecs as it comes?
    fn as_it_comes(self, codecs: Option<&str>) -> bool {
        let Some(codecs) = codecs else { return false };
        self.aac && codecs.split(',').map(str::trim).all(|c| c == "mp4a.40.2" || (self.he && (c == "mp4a.40.5" || c == "mp4a.40.29")))
    }

    /// The best rendition: the fattest the connection carries, among those
    /// the player takes as they come if any fit; the thinnest if none fit.
    fn pick<'a>(self, variants: &'a [m3u8_rs::VariantStream]) -> Option<&'a m3u8_rs::VariantStream> {
        let audio: Vec<_> = variants.iter().filter(|v| !v.is_i_frame && v.resolution.is_none()).collect();
        let kbps = |v: &m3u8_rs::VariantStream| v.average_bandwidth.unwrap_or(v.bandwidth) / 1000;
        let fits: Vec<_> = audio.iter().copied().filter(|v| self.max_kbps == 0 || kbps(v) <= u64::from(self.max_kbps)).collect();
        let native: Vec<_> = fits.iter().copied().filter(|v| self.as_it_comes(v.codecs.as_deref())).collect();
        if let Some(best) = native.iter().max_by_key(|v| v.bandwidth) {
            return Some(best);
        }
        fits.iter().max_by_key(|v| v.bandwidth).or_else(|| audio.iter().min_by_key(|v| v.bandwidth)).copied()
    }
}

/// Fetch `url` into `out`. For a live HLS stream, `origin` hears the
/// broadcast time (unix ms) of the first segment fetched, when the playlist
/// dates its segments.
pub async fn feed(url: &str, out: &mut (impl AsyncWrite + Unpin), origin: &(dyn Fn(i64) + Send + Sync)) -> Result<(), String> {
    feed_wanting(url, out, origin, Want::default()).await
}

/// [`feed`], taking the HLS rendition that suits `want`.
pub async fn feed_wanting(url: &str, out: &mut (impl AsyncWrite + Unpin), origin: &(dyn Fn(i64) + Send + Sync), want: Want) -> Result<(), String> {
    let url = outbound::url(url)?;
    if is_manifest(url.as_str()) {
        // Never let a nested URI expand the provider's host permissions.
        let client = outbound::client()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())?;
        if url.path().to_ascii_lowercase().ends_with(".mpd") {
            let doc = manifest(&client, &url).await?;
            for path in dash(&doc)? {
                segment(&client, &url, &path, out).await?;
            }
            return Ok(());
        }
        return hls(&client, url, out, origin, want).await;
    }
    let client = outbound::client()
        .read_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = request(&client, &url).await?;
    while let Some(bytes) = response.chunk().await.map_err(|_| "Audio read failed")? {
        out.write_all(&bytes)
            .await
            .map_err(|_| "Audio pipe closed")?;
    }
    Ok(())
}

const MAX_SEGMENT: usize = 8 << 20;
const MAX_COUNT: usize = 4096;

fn resolve(base: &Url, path: &str) -> Result<Url, String> {
    let url = base.join(path).map_err(|_| "Invalid media reference")?;
    if base.origin() != url.origin() || url.as_str().len() > 8192 {
        return Err("Out-of-scope media reference".into());
    }
    outbound::url(url.as_str())
}

async fn manifest(client: &Client, url: &Url) -> Result<Vec<u8>, String> {
    outbound::bounded(request(client, url).await?, 512 << 10).await
}

async fn segment(
    client: &Client,
    base: &Url,
    path: &str,
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<(), String> {
    let bytes =
        outbound::bounded(request(client, &resolve(base, path)?).await?, MAX_SEGMENT).await?;
    if bytes.is_empty() {
        return Err("Empty segment".into());
    }
    // Frame each segment for the worker so demuxing never reads across a segment boundary.
    out.write_u32(bytes.len() as u32)
        .await
        .map_err(|_| "Audio pipe closed")?;
    out.write_all(&bytes)
        .await
        .map_err(|_| "Audio pipe closed".to_string())
}

async fn hls(
    client: &Client,
    mut url: Url,
    out: &mut (impl AsyncWrite + Unpin),
    origin: &(dyn Fn(i64) + Send + Sync),
    want: Want,
) -> Result<(), String> {
    use m3u8_rs::{AlternativeMediaType, Playlist};
    let mut next = None;
    let mut init = None;
    let mut master = false;
    let mut idle = 0;
    loop {
        let doc = manifest(client, &url).await?;
        std::str::from_utf8(&doc).map_err(|_| "Invalid HLS text")?;
        let playlist = m3u8_rs::parse_playlist_res(&doc).map_err(|_| "Invalid HLS playlist")?;
        let list = match playlist {
            Playlist::MasterPlaylist(m)
                if !master && next.is_none() && m.session_key.is_empty() =>
            {
                let path = m
                    .alternatives
                    .iter()
                    .filter(|a| a.media_type == AlternativeMediaType::Audio)
                    .find_map(|a| a.uri.as_deref())
                    .or_else(|| want.pick(&m.variants).map(|v| v.uri.as_str()))
                    .ok_or("No audio rendition")?;
                url = resolve(&url, path)?;
                master = true;
                continue;
            }
            Playlist::MasterPlaylist(_) => return Err("Unsupported HLS master".into()),
            Playlist::MediaPlaylist(m) => m,
        };
        if list.segments.len() > MAX_COUNT || list.segments.is_empty() {
            return Err("Invalid HLS segment count".into());
        }
        let start = next.unwrap_or(if list.end_list {
            list.media_sequence
        } else {
            list.media_sequence
                .saturating_add(list.segments.len().saturating_sub(3) as u64)
        });
        if next.is_none()
            && let Some(ms) = std::str::from_utf8(&doc).ok().and_then(|text| crate::shared::segment_time_ms(text, start))
        {
            origin(ms);
        }
        let before = next;
        for (index, s) in list.segments.iter().enumerate() {
            if s.key.is_some() || s.byte_range.is_some() || s.discontinuity {
                return Err("Unsupported HLS encryption, range or discontinuity".into());
            }
            if let Some(map) = &s.map {
                if map.byte_range.is_some() || init.as_ref().is_some_and(|old| old != &map.uri) {
                    return Err("Unsupported HLS initialization change".into());
                }
                if init.is_none() {
                    segment(client, &url, &map.uri, out).await?;
                    init = Some(map.uri.clone());
                }
            }
            let seq = list
                .media_sequence
                .checked_add(index as u64)
                .ok_or("Bad HLS sequence")?;
            if seq < start {
                continue;
            }
            segment(client, &url, &s.uri, out).await?;
            next = Some(seq.checked_add(1).ok_or("Bad HLS sequence")?);
        }
        if list.end_list {
            return Ok(());
        }
        idle = if before == next { idle + 1 } else { 0 };
        if idle > 12 {
            return Err("Stalled HLS playlist".into());
        }
        tokio::time::sleep(Duration::from_millis(
            list.target_duration.clamp(2, 20) * 500,
        ))
        .await;
    }
}

// Static, single-period fMP4 audio. Keep the template vocabulary deliberately small.
fn dash(data: &[u8]) -> Result<Vec<String>, String> {
    let doc = roxmltree::Document::parse_with_options(
        std::str::from_utf8(data).map_err(|_| "Invalid MPD")?,
        roxmltree::ParsingOptions {
            nodes_limit: 16384,
            ..Default::default()
        },
    )
    .map_err(|_| "Invalid MPD")?;
    let root = doc.root_element();
    if !root.has_tag_name("MPD")
        || root.attribute("type").unwrap_or("static") != "static"
        || root.children().filter(|n| n.has_tag_name("Period")).count() != 1
        || root
            .descendants()
            .any(|n| n.has_tag_name("ContentProtection") || n.has_tag_name("BaseURL"))
    {
        return Err("Unsupported DASH presentation".into());
    }
    let rep = root
        .descendants()
        .find(|n| {
            n.has_tag_name("Representation")
                && n.ancestors().take(2).any(|a| {
                    a.attribute("mimeType") == Some("audio/mp4")
                        || a.attribute("contentType") == Some("audio")
                })
        })
        .ok_or("Missing audio representation")?;
    let template = rep
        .ancestors()
        .take(2)
        .find_map(|n| n.children().find(|c| c.has_tag_name("SegmentTemplate")))
        .ok_or("Missing DASH template")?;
    let timeline = template
        .children()
        .find(|n| n.has_tag_name("SegmentTimeline"))
        .ok_or("Missing DASH timeline")?;
    let id = rep.attribute("id").unwrap_or("");
    let mut number = template
        .attribute("startNumber")
        .unwrap_or("1")
        .parse::<u64>()
        .map_err(|_| "Invalid DASH number")?;
    let mut time = 0u64;
    let mut paths = Vec::new();
    let mut total = 0;
    let mut add = |name: &str, number: u64, time: u64| -> Result<(), String> {
        let pattern = template.attribute(name).ok_or("Missing DASH URL")?;
        if id.len() > 128 || pattern.len() > 1024 || paths.len() >= MAX_COUNT {
            return Err("DASH template too large".into());
        }
        let path = pattern
            .replace("$RepresentationID$", id)
            .replace("$Number$", &number.to_string())
            .replace("$Number%05d$", &format!("{number:05}"))
            .replace("$Time$", &time.to_string());
        total += path.len();
        if path.contains('$') || total > 2 << 20 {
            return Err("Unsupported DASH template".into());
        }
        paths.push(path);
        Ok(())
    };
    add("initialization", number, time)?;
    for s in timeline.children().filter(|n| n.has_tag_name("S")) {
        if let Some(t) = s.attribute("t") {
            time = t.parse().map_err(|_| "Invalid DASH time")?;
        }
        let d = s
            .attribute("d")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|d| *d != 0)
            .ok_or("Invalid DASH duration")?;
        let r = s
            .attribute("r")
            .unwrap_or("0")
            .parse::<u32>()
            .map_err(|_| "Unsupported DASH repeat")?;
        for _ in 0..=r {
            add("media", number, time)?;
            time = time.checked_add(d).ok_or("Invalid DASH time")?;
            number = number.checked_add(1).ok_or("Invalid DASH number")?;
        }
    }
    if paths.len() < 2 {
        return Err("Empty DASH timeline".into());
    }
    Ok(paths)
}

// Runs only inside the decoder process. Join elementary audio across segments
// so AAC decoder state and resampling phase survive playlist boundaries.
pub struct Segments<R> {
    input: R,
    pending: std::io::Cursor<Vec<u8>>,
}
impl<R> Segments<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            pending: Default::default(),
        }
    }
}
impl<R: std::io::Read> std::io::Read for Segments<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use mpeg2ts::{
            pes::{PesPacketReader, ReadPesPacket},
            ts::TsPacketReader,
        };
        use std::io::Error;
        let n = self.pending.read(out)?;
        if n != 0 || out.is_empty() {
            return Ok(n);
        }
        let mut size = [0; 4];
        if self.input.read(&mut size[..1])? == 0 {
            return Ok(0);
        }
        self.input.read_exact(&mut size[1..])?;
        let size = u32::from_be_bytes(size) as usize;
        if !(1..=MAX_SEGMENT).contains(&size) {
            return Err(Error::other("Invalid segment length"));
        }
        let mut data = vec![0; size];
        self.input.read_exact(&mut data)?;
        if data[0] == 0x47 && data.get(188) == Some(&0x47) {
            let mut pes = PesPacketReader::new(TsPacketReader::new(data.as_slice()));
            let mut audio = Vec::new();
            let mut stream = None;
            while let Some(p) = pes
                .read_pes_packet()
                .map_err(|_| Error::other("Invalid TS"))?
            {
                let id = p.header.stream_id;
                if id.is_audio() && *stream.get_or_insert(id) == id {
                    audio.extend_from_slice(&p.data)
                }
            }
            if audio.is_empty() {
                return Err(Error::other("No audio in TS"));
            }
            data = audio;
        }
        self.pending = std::io::Cursor::new(data);
        self.pending.read(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn only_follow_same_origin_references() {
        let base = Url::parse("https://radio.example/live/set.m3u8?key=secret").unwrap();
        assert!(is_manifest(base.as_str()));
        assert!(is_manifest("https://radio.example/album.MPD#foo"));
        assert!(!is_manifest("https://radio.example/song?src=.mpd"));
        assert_eq!(
            resolve(&base, "../part.ts").unwrap().as_str(),
            "https://radio.example/part.ts"
        );
        for uri in [
            "file:///tmp/foo",
            "//other.example/one",
            "http://radio.example/song",
            "https://x@radio.example/song",
        ] {
            assert!(resolve(&base, uri).is_err());
        }
    }

    #[test]
    fn dash_audio_timeline() {
        let mpd = r#"<MPD><Period><AdaptationSet contentType="audio">
            <SegmentTemplate startNumber="8" initialization="init-$RepresentationID$" media="$Time$-$Number%05d$">
            <SegmentTimeline><S t="90" d="20" r="1"/><S d="12"/></SegmentTimeline>
            </SegmentTemplate><Representation id="a"/></AdaptationSet></Period></MPD>"#;
        assert_eq!(
            dash(mpd.as_bytes()).unwrap(),
            ["init-a", "90-00008", "110-00009", "130-00010"]
        );
        for bad in [
            mpd.replace("r=\"1\"", "r=\"-1\""),
            mpd.replace("r=\"1\"", "r=\"5000\""),
            mpd.replace("<MPD>", "<MPD type=\"dynamic\">"),
            mpd.replace("<Period>", "<Period><ContentProtection/>"),
        ] {
            assert!(dash(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn join_framed_audio_and_reject_truncated_segments() {
        let mut bytes = Vec::new();
        Segments::new(&b"\0\0\0\x02ab\0\0\0\x01c"[..])
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, b"abc");
        for bad in [&b"\0"[..], b"\0\0\0\x05a", b"\0\0\0\0", b"\xff\xff\xff\xff"] {
            assert!(Segments::new(bad).read_to_end(&mut Vec::new()).is_err());
        }
    }
}

#[cfg(test)]
mod want_tests {
    use super::Want;

    const BBC: &str = "#EXTM3U\n#EXT-X-VERSION:3\n\
#EXT-X-STREAM-INF:BANDWIDTH=56000,AVERAGE-BANDWIDTH=51000,CODECS=\"mp4a.40.5\"\na48.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=112000,AVERAGE-BANDWIDTH=102000,CODECS=\"mp4a.40.5\"\na96.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=150000,AVERAGE-BANDWIDTH=136000,CODECS=\"mp4a.40.2\"\na128.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=374000,AVERAGE-BANDWIDTH=340000,CODECS=\"mp4a.40.2\"\na320.m3u8\n";

    fn pick(want: Want) -> String {
        let Ok(m3u8_rs::Playlist::MasterPlaylist(m)) = m3u8_rs::parse_playlist_res(BBC.as_bytes()) else { panic!() };
        want.pick(&m.variants).unwrap().uri.clone()
    }

    #[test]
    fn best_rendition_for_each_player() {
        let any = Want::default();
        let lc = Want { aac: true, ..any };
        let he = Want { aac: true, he: true, ..any };
        assert_eq!(pick(any), "a320.m3u8");
        assert_eq!(pick(he), "a320.m3u8");
        assert_eq!(pick(Want { max_kbps: 200, ..lc }), "a128.m3u8");
        assert_eq!(pick(Want { max_kbps: 128, ..he }), "a96.m3u8");
        // No AAC-LC fits: the fattest that does, converted on the way.
        assert_eq!(pick(Want { max_kbps: 128, ..lc }), "a96.m3u8");
        assert_eq!(pick(Want { max_kbps: 20, ..he }), "a48.m3u8");
    }
}
