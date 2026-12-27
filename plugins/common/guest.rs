// Shared by Trill's bundled data-provider plugins: `include!` this after
// defining `const SERVICE: &str` and `fn run(input: Value) -> Result<Value, String>`.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

#[link(wasm_import_module = "trill")]
unsafe extern "C" {
    fn http_get(url: *const u8, length: usize, cache_secs: u32) -> i32;
    fn http_copy(destination: *mut u8, length: usize);
}

/// GET a JSON document; `Ok(None)` when the service has no such record (404).
fn get_json(url: &str, cache_secs: u32) -> Result<Option<Value>, String> {
    let size = unsafe { http_get(url.as_ptr(), url.len(), cache_secs) };
    if size == -404 {
        return Ok(None);
    }
    if size < 0 {
        return Err(format!("{SERVICE} returned {}", -size));
    }
    let mut data = vec![0; size as usize];
    unsafe { http_copy(data.as_mut_ptr(), data.len()) };
    serde_json::from_slice(&data).map(Some).map_err(|_| format!("Invalid {SERVICE} response"))
}

/// A page of plain text (`None` when it isn't there).
#[allow(dead_code)]
fn get_text(url: &str, cache_secs: u32) -> Result<Option<String>, String> {
    get_start(url, cache_secs, usize::MAX)
}

/// Only the first `most` bytes of a page, for one too long to read whole.
#[allow(dead_code)]
fn get_start(url: &str, cache_secs: u32, most: usize) -> Result<Option<String>, String> {
    let size = unsafe { http_get(url.as_ptr(), url.len(), cache_secs) };
    if size == -404 {
        return Ok(None);
    }
    if size < 0 {
        return Err(format!("{SERVICE} returned {}", -size));
    }
    let mut data = vec![0; (size as usize).min(most)];
    unsafe { http_copy(data.as_mut_ptr(), data.len()) };
    Ok(Some(String::from_utf8_lossy(&data).into_owned()))
}

const QUERY: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// Percent-encode a query value or path segment.
fn enc(text: &str) -> String {
    let text: String = text.chars().take(300).collect();
    utf8_percent_encode(&text, QUERY).to_string()
}

/// Lowercase letters and digits only, for comparing names: "AC/DC" = "ac dc".
fn fold(text: &str) -> String {
    let lower = text.to_lowercase().replace('&', " and ");
    lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Text with HTML tags removed, entities decoded and whitespace collapsed.
#[allow(dead_code)]
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'")
        .replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").replace("&ndash;", "–").replace("&mdash;", "—");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(dead_code)]
fn input_text(input: &Value, key: &str) -> String {
    input[key].as_str().unwrap_or_default().trim().to_string()
}

#[allow(dead_code)]
fn setting(input: &Value, key: &str) -> String {
    input["settings"][key].as_str().unwrap_or_default().trim().to_string()
}

#[unsafe(no_mangle)]
extern "C" fn trill_alloc(length: usize) -> *mut u8 {
    Box::into_raw(vec![0; length].into_boxed_slice()).cast()
}

// Invocations receive a fresh instance, which owns the returned allocation.
#[unsafe(no_mangle)]
extern "C" fn trill_run(input: *const u8, length: usize) -> u64 {
    let input = unsafe { std::slice::from_raw_parts(input, length) };
    let response = match serde_json::from_slice(input).map_err(|e| e.to_string()).and_then(run) {
        Ok(value) => json!({"result": value}),
        Err(error) => json!({"error": error}),
    };
    let body = serde_json::to_vec(&response).expect("plugin response").into_boxed_slice();
    let len = body.len() as u64;
    (Box::into_raw(body).cast::<u8>() as u64) << 32 | len
}
