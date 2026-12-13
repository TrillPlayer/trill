use crate::{artfetch, cast, library, outbound, plugins, podcasts, shared, slimproto, stream};

pub(crate) fn exercise(data: &[u8]) {
    let Some((&kind, body)) = data.split_first() else {
        return;
    };
    match kind % 8 {
        0 => {
            if let Some((op, payload)) = body.split_first_chunk() {
                let _ = slimproto::parse_client(op, payload);
            }
            let _ = slimproto::parse_helo(body);
            let _ = slimproto::parse_stat(body);
            let _ = slimproto::discovery_tags(body);
        }
        1 => {
            let _ = cast::decode(body);
        }
        2 => {
            if let Ok(s) = std::str::from_utf8(body) {
                let feed = podcasts::parse_feed(s);
                for episode in feed.episodes {
                    assert!(episode.duration_ms <= i64::MAX as u64);
                    let _ = outbound::url(&episode.url);
                }
                let _ = shared::segment_time_ms(s, 1);
                let _ = shared::segment_time_ms(s, u64::MAX);
            }
        }
        3 => {
            if let Some((1..=256, 1..=256)) = artfetch::dimensions(body) {
                let _ = library::artwork::decode_scaled(body, 64, 64);
            }
            if let Ok(s) = std::str::from_utf8(body) {
                let spec = library::artwork::parse_spec(s);
                assert!(spec.w <= 2000 && spec.h <= 2000);
            }
        }
        4 => {
            if let Ok(v) = serde_json::from_slice(body) {
                let _ = plugins::tracks::Meta::from_value(&v);
            }
            if let Ok(s) = std::str::from_utf8(body) {
                if let Ok(url) = outbound::url(s) {
                    assert!(matches!(url.scheme(), "http" | "https"));
                    assert!(url.username().is_empty() && url.password().is_none());
                }
                let _ = library::scan::split_credit(s, &Default::default());
            }
        }
        5 => {
            let _ = stream::flac_frame_header(body, 4096);
        }
        7 => worker(body),
        _ => {
            let _ = lofty::probe::Probe::new(std::io::Cursor::new(body))
                .guess_file_type()
                .and_then(|probe| probe.read().map_err(std::io::Error::other));
        }
    }
}

/// The audio worker's parsers. A panic in a dependency (a decoder or demuxer
/// we don't own) only ends that worker, in its sandbox, so note where it
/// was once and carry on to find more. A panic in Trill's own code is a bug.
fn worker(body: &[u8]) {
    use std::sync::{Mutex, Once};
    static HOOK: Once = Once::new();
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    thread_local!(static WHERE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });
    HOOK.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            if at.starts_with("src/") {
                default(info);
            }
            WHERE.with(|w| *w.borrow_mut() = at);
        }));
    });
    if std::panic::catch_unwind(|| crate::audio::job::fuzz(body)).is_err() {
        let at = WHERE.with(|w| w.borrow().clone());
        if at.starts_with("src/") {
            std::process::abort();
        }
        let mut seen = SEEN.lock().unwrap();
        if !seen.contains(&at) {
            eprintln!("DEPENDENCY PANIC (contained by the worker) at {at}");
            seen.push(at);
        }
    }
}
