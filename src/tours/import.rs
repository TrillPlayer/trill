//! Server-side imports. Only an admin starts one. Work continues if the
//! browser goes away or an assistant tool call reaches its time limit.
use super::*;
use futures_util::{StreamExt, stream};
use reqwest::{Client, Url};
use scraper::{ElementRef, Html, Selector};
use std::collections::HashSet;

#[derive(Deserialize)]
pub struct Request {
    url: Option<String>,
    guide: Option<Doc>,
    kind: Option<String>,
    #[serde(default = "yes")]
    images: bool,
}

fn yes() -> bool {
    true
}

#[derive(Default, Serialize)]
struct Progress {
    job: String,
    running: bool,
    entries: usize,
    pictures_checked: usize,
    pictures_total: usize,
    result: Option<Value>,
    error: Option<String>,
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);

fn status(job: Option<&str>) -> Result<Value, String> {
    let lock = JOB.lock();
    if let Some(id) = job
        && lock.as_ref().is_none_or(|j| j.job != id)
    {
        return Err("That import is no longer running. Check Listening Guides.".into());
    }
    Ok(serde_json::to_value(lock.as_ref()).unwrap_or_default())
}

fn update(f: impl FnOnce(&mut Progress)) {
    if let Some(job) = JOB.lock().as_mut() {
        f(job);
    }
}

fn start(server: Arc<Server>, me: Caller, request: Request) -> Result<String, String> {
    if !me.admin || !enabled(&server) {
        return Err("An admin must enable Listening Guides first".into());
    }
    if request.url.is_some() == request.guide.is_some() {
        return Err("Give either the page URL or a structured guide".into());
    }
    if let Some(url) = &request.url {
        address(url)?;
    }
    if let Some(doc) = &request.guide {
        validate(doc)?;
    }
    let id = format!("{:016x}", fastrand::u64(..));
    {
        let mut lock = JOB.lock();
        if let Some(p) = lock.as_ref().filter(|p| p.running) {
            return Err(format!("Import {} is already running", p.job));
        }
        *lock = Some(Progress { job: id.clone(), running: true, ..Default::default() });
    }
    tokio::spawn(async move {
        let result = run(server, me, request).await;
        update(|p| {
            p.running = false;
            match result {
                Ok(v) => p.result = Some(v),
                Err(e) => p.error = Some(e),
            }
        });
    });
    Ok(id)
}

pub async fn import_guide(server: Arc<Server>, me: Caller, args: &Value) -> Result<Value, String> {
    if !me.admin {
        return Err("Only admins can import guides".into());
    }
    let id = if let Some(job) = args["job"].as_str() {
        job.to_string()
    } else {
        start(server, me, serde_json::from_value(args.clone()).map_err(|e| e.to_string())?)?
    };
    for _ in 0..20 {
        if status(Some(&id))?["running"] != true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    status(Some(&id))
}

pub(super) async fn api_import(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(r): axum::Json<Request>,
) -> Response {
    let me = match crate::http::check_admin(&server, addr, &headers).await {
        Ok(me) => me,
        Err(r) => return r,
    };
    match start(server, me, r) {
        Ok(job) => axum::Json(json!({"job":job})).into_response(),
        Err(e) => fail(StatusCode::BAD_REQUEST, &e),
    }
}

#[derive(Deserialize)]
pub(super) struct StatusQuery {
    job: Option<String>,
}

pub(super) async fn api_status(
    State(server): S,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<StatusQuery>,
) -> Response {
    if let Err(r) = crate::http::check_admin(&server, addr, &headers).await {
        return r;
    }
    match status(q.job.as_deref()) {
        Ok(v) => axum::Json(v).into_response(),
        Err(e) => fail(StatusCode::NOT_FOUND, &e),
    }
}

// Outbound's DNS filter handles hostnames. Unlike media streams, imports
// never need the household's explicitly allowed private IP exceptions.
fn address(s: &str) -> Result<Url, String> {
    let url = crate::outbound::url(s)?;
    if url.scheme() != "https" || url.port().is_some() || url.domain().is_none() {
        return Err("Use a public HTTPS page".into());
    }
    Ok(url)
}

async fn fetch(client: &Client, url: Url, limit: usize) -> Result<(Url, Vec<u8>), String> {
    let r = client.get(url).send().await.map_err(|e| e.without_url().to_string())?;
    if !r.status().is_success() {
        return Err(format!("Publisher returned HTTP {}", r.status()));
    }
    Ok((r.url().clone(), crate::outbound::bounded(r, limit).await?))
}

/// Keep the directory and its portable export small even for long lists.
async fn artwork(client: &Client, src: &str, size: u32) -> Option<(&'static str, Vec<u8>)> {
    let (_, data) = fetch(client, address(src).ok()?, MAX_IMAGE).await.ok()?;
    let mime = sniff(&data)?;
    if data.len() <= 45_000 || mime == "image/webp" {
        return Some((mime, data));
    }
    tokio::task::spawn_blocking(move || {
        let image = crate::library::artwork::decode_scaled(&data, size, size)?;
        let mut jpeg = Vec::new();
        let thumb = image.thumbnail(size, size).to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80).encode_image(&thumb).ok()?;
        if jpeg.len() < data.len() { Some(("image/jpeg", jpeg)) } else { Some((mime, data)) }
    })
    .await
    .ok()
    .flatten()
}

async fn run(server: Arc<Server>, me: Caller, request: Request) -> Result<Value, String> {
    let client = crate::outbound::client()
        .timeout(Duration::from_secs(18))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 || address(a.url().as_str()).is_err() {
                a.error("Blocked guide redirect")
            } else {
                a.follow()
            }
        }))
        .build()
        .map_err(|e| e.to_string())?;
    let mut doc = match request.guide {
        Some(doc) => doc,
        None => scrape(&client, request.url.as_deref().unwrap_or_default(), request.kind.as_deref()).await?,
    };
    validate(&doc)?;
    if get_tour(&doc.id).is_some() {
        return Err(format!("{} is already in Listening Guides", doc.id));
    }
    let mut pictures = Vec::new();
    let mut bytes = 0;
    let has_cover = doc.cover.is_some();
    let entries = doc.stops.len();
    let mut refs: Vec<_> = doc.cover.iter_mut().chain(doc.stops.iter_mut().flat_map(|s| &mut s.images)).collect();
    if refs.len() > MAX_ENTRIES + 1 {
        return Err("Too many pictures".into());
    }
    let urls: Vec<_> = refs.iter_mut().map(|im| std::mem::take(&mut im.src)).collect();
    update(|p| {
        p.entries = entries;
        p.pictures_total = if request.images { urls.len() } else { 0 };
    });
    if request.images {
        // Keep manifest order so image URLs remain stable after a restart.
        let requests = stream::iter(urls.into_iter().enumerate())
            .map(|(n, src)| {
                let client = &client;
                let size = if n == 0 && has_cover { 1280 } else { 400 };
                async move { (n, artwork(client, &src, size).await) }
            })
            .buffered(5);
        futures_util::pin_mut!(requests);
        while let Some((n, picture)) = requests.next().await {
            update(|p| p.pictures_checked += 1);
            if let Some((mime, data)) = picture
                && bytes + data.len() <= MAX_IMAGES
            {
                refs[n].src = pictures.len().to_string();
                bytes += data.len();
                pictures.push((mime, Bytes::from(data)));
            }
        }
    }
    drop(refs);
    doc.cover = doc.cover.filter(|im| !im.src.is_empty());
    for stop in &mut doc.stops {
        stop.images.retain(|im| !im.src.is_empty());
    }
    if !enabled(&server) {
        return Err("Listening Guides was disabled".into());
    }
    tokio::task::spawn_blocking(move || install(&server, &me, doc, pictures)).await.map_err(|e| e.to_string())?
}

fn clean(s: &str) -> String {
    s.replace(['\u{feff}', '\u{200b}'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text(e: ElementRef<'_>) -> String {
    clean(&e.text().collect::<String>())
}

// A single HTML paragraph can contain several paragraphs separated by
// line breaks. Preserve the boundaries without accepting any markup.
fn prose(e: ElementRef<'_>) -> String {
    let mut parts = Vec::new();
    let mut line = String::new();
    for node in e.descendants() {
        if let Some(t) = node.value().as_text() {
            line.push_str(t);
        } else if node.value().as_element().is_some_and(|el| el.name() == "br") {
            parts.push(clean(&line));
            line.clear();
        }
    }
    parts.push(clean(&line));
    parts.retain(|s| !s.is_empty());
    parts.join("\n\n")
}

fn plain(html: &str) -> String {
    let html = Html::parse_fragment(html);
    let paragraphs =
        html.select(&Selector::parse("p").unwrap()).map(prose).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    if paragraphs.is_empty() { text(html.root_element()) } else { paragraphs.join("\n\n") }
}

fn guide(title: String, url: &Url) -> Doc {
    let host = url.domain().unwrap_or("").trim_start_matches("www.");
    let id = deunicode::deunicode(&title)
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(60)
        .collect::<String>();
    Doc {
        trill_guide: 1,
        id: id.trim_end_matches('-').to_string(),
        sources: vec![Source { title: title.clone(), url: url.to_string() }],
        title,
        author: host.into(),
        subtitle: String::new(),
        summary: String::new(),
        cover: None,
        intro: String::new(),
        section_intros: HashMap::new(),
        outro: String::new(),
        stops: vec![],
        licence: String::new(),
    }
}

fn entry(album: bool, artist: &str, title: &str, rank: Option<u32>) -> Stop {
    let recording = Recording { artist: clean(artist), title: clean(title), album: String::new() };
    Stop {
        item: if album { Item::Album(recording) } else { Item::Song(recording) },
        title: String::new(),
        rank,
        section: String::new(),
        subtitle: String::new(),
        text: String::new(),
        url: String::new(),
        images: vec![],
        quote: None,
        detour: false,
    }
}

fn picture(url: &Url, src: &str, credit: &str) -> Option<Image> {
    let src = url.join(src).ok().filter(|u| !src.is_empty() && address(u.as_str()).is_ok())?;
    Some(Image {
        src: src.to_string(),
        credit: credit.into(),
        link: url.to_string(),
        licence: String::new(),
        caption: String::new(),
    })
}

fn is_album(title: &str, kind: Option<&str>) -> bool {
    match kind {
        Some("album") => true,
        Some("song") => false,
        _ => !title.to_lowercase().split_whitespace().any(|w| matches!(w, "songs" | "tracks" | "singles")),
    }
}

async fn scrape(client: &Client, source: &str, kind: Option<&str>) -> Result<Doc, String> {
    let (url, bytes) = fetch(client, address(source)?, 6 << 20).await?;
    let html = String::from_utf8_lossy(&bytes);
    let Some(first) = gallery(&html)? else { return headings(&html, &url, kind) };
    let mut doc = guide(plain(&first.title), &url);
    gallery_intro(&mut doc, &Html::parse_document(&html), &url);
    let album = is_album(&doc.title, kind);
    let count = first.count.parse::<usize>().map_err(|_| "Missing list length")?;
    if count == 0 || count > MAX_ENTRIES {
        return Err("Invalid list length".into());
    }
    let mut page = first;
    let mut ranks = HashSet::new();
    for _ in 0..20 {
        for row in page.rows {
            if row.rank as usize > count || !ranks.insert(row.rank) {
                return Err("Unexpected or repeated list rank".into());
            }
            doc.stops.push(gallery_entry(row, album, &url)?);
        }
        update(|p| p.entries = doc.stops.len());
        if doc.stops.len() == count {
            return Ok(doc);
        }
        if page.next.is_empty() {
            break;
        }
        let next = address(&page.next)?;
        if next.origin() != url.origin() {
            return Err("List pagination left the publisher".into());
        }
        let (location, bytes) = fetch(client, next, 6 << 20).await?;
        if location.origin() != url.origin() {
            return Err("List pagination left the publisher".into());
        }
        page = gallery(&String::from_utf8_lossy(&bytes))?.ok_or("Missing list on next page")?;
    }
    Err(format!("Found only {} of {count} entries. Try the first page of the list.", doc.stops.len()))
}

/// Read the publisher's JSON data without evaluating scripts.
#[derive(Deserialize)]
struct Gallery {
    #[serde(rename = "galleryTitle")]
    title: String,
    #[serde(rename = "galleryCount")]
    count: String,
    #[serde(rename = "gallery")]
    rows: Vec<Row>,
    #[serde(rename = "nextPageLink", default)]
    next: String,
}

#[derive(Deserialize)]
struct Row {
    title: String,
    subtitle: Option<String>,
    #[serde(rename = "positionDisplay")]
    rank: u32,
    #[serde(default)]
    description: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    sizes: Value,
    image: Option<String>,
    credit: Option<String>,
}

fn gallery(html: &str) -> Result<Option<Gallery>, String> {
    let Some((_, data)) = html.split_once("var pmcGalleryExports =") else { return Ok(None) };
    Gallery::deserialize(&mut serde_json::Deserializer::from_str(data))
        .map(Some)
        .map_err(|e| format!("Invalid gallery: {e}"))
}

fn gallery_entry(row: Row, album: bool, url: &Url) -> Result<Stop, String> {
    let heading = plain(&row.title);
    let (artist, title) = split_title(&heading).ok_or_else(|| format!("No artist and title at rank {}", row.rank))?;
    let mut stop = entry(album, artist, title, Some(row.rank));
    stop.subtitle = row.subtitle.as_deref().map(plain).unwrap_or_default();
    stop.text = plain(&row.description);
    if let Ok(base) = address(&row.url)
        && let Ok(link) = base.join(&format!("{}/", row.slug))
        && link.origin() == url.origin()
    {
        stop.url = link.to_string();
    }
    if let Some(src) = row.sizes["pmc-gallery-s"]["src"].as_str().or(row.image.as_deref())
        && let Some(im) = picture(url, src, row.credit.as_deref().unwrap_or(""))
    {
        stop.images.push(im);
    }
    Ok(stop)
}

fn split_title(s: &str) -> Option<(&str, &str)> {
    for sep in [", ‘", ", ’", ", “", ", \"", ", '", " – ", " — ", " - ", ": "] {
        if let Some((a, b)) = s.split_once(sep) {
            let t = if sep.starts_with(',') { b.strip_suffix(['’', '”', '\'', '"']).unwrap_or(b) } else { b };
            return Some((a.trim(), t.trim()));
        }
    }
    None
}

/// Use the article's own lead image and byline. A ranked record is a
/// fallback for the shelf, never a substitute for a missing introduction.
fn article_header(doc: &mut Doc, page: &Html, url: &Url) {
    let first = |selector: &str| page.select(&Selector::parse(selector).unwrap()).next();
    let meta = |selector: &str| first(selector).and_then(|el| el.attr("content")).map(clean).unwrap_or_default();
    doc.summary = first(".sm-standfirst__text")
        .map(text)
        .unwrap_or_else(|| meta("meta[property='og:description'], meta[name='description']"));
    if doc.summary == doc.title {
        doc.summary.clear();
    }
    let author = first(".sm-byline__author, .author-name")
        .map(text)
        .unwrap_or_else(|| meta("meta[name='author'], meta[property='og:site_name']"));
    if !author.is_empty() {
        doc.author = author.strip_prefix("By ").unwrap_or(&author).to_string();
    }
    doc.subtitle = first(".sm-byline__date, header time").map(text).unwrap_or_default();
    doc.cover = picture(url, &meta("meta[property='og:image']"), "");
}

fn gallery_intro(doc: &mut Doc, page: &Html, url: &Url) {
    article_header(doc, page, url);
    let mut intro = vec![];
    let mut credits = vec![];
    let mut in_credits = false;
    let parts = Selector::parse(".pmc_list p, .pmc_list h3, .pmc-fallback-list-items").unwrap();
    for el in page.select(&parts) {
        // The fallback list contains the same reviews as the gallery JSON.
        if el.value().classes().any(|c| c == "pmc-fallback-list-items") {
            break;
        }
        if el.value().name() == "h3" {
            in_credits = text(el).eq_ignore_ascii_case("written by");
            continue;
        }
        let line = prose(el);
        if line.is_empty() {
            continue;
        }
        if in_credits {
            credits.push(line);
        } else {
            intro.push(line);
        }
    }
    doc.intro = intro.join("\n\n");
    if !credits.is_empty() {
        doc.outro = format!("Written by {}", credits.join(", "));
    }
}

/// Heading-based articles, including responsive layouts that repeat a
/// countdown for small screens. Banner alt text often carries the full
/// album name and the rank that are missing from the visible heading.
fn headings(html: &str, url: &Url, kind: Option<&str>) -> Result<Doc, String> {
    let page = Html::parse_document(html);
    let title = page
        .select(&Selector::parse("h1").unwrap())
        .next()
        .or_else(|| page.select(&Selector::parse("title").unwrap()).next())
        .map(text)
        .ok_or("No article title")?;
    let mut doc = guide(title, url);
    article_header(&mut doc, &page, url);
    let story = html.contains("sm-crosshead__text");
    let selector = if story { ".sm-crosshead__text, .sm-text__text, .sm-picture img" } else { "h2, h3, p, img" };
    let mut album = is_album(&doc.title, kind);
    if story && doc.title.to_lowercase().contains("albums") && kind.is_none() {
        album = true;
    }
    let mut seen = HashSet::new();
    let selector = Selector::parse(selector).unwrap();
    let mut nodes = page.select(&selector).peekable();
    // Restrict lead paragraphs to the article. Skip menus and page furniture.
    let lead = Selector::parse(if story { ".sm-text__text" } else { "article p, main p" }).unwrap();
    let mut intro = vec![];
    while let Some(el) = nodes.next_if(|e| !matches!(e.value().name(), "h2" | "h3")) {
        if lead.matches(&el) {
            let line = prose(el);
            if !line.is_empty() && line != doc.summary {
                intro.push(line);
            }
        }
    }
    doc.intro = intro.join("\n\n");
    while let Some(h) = nodes.next() {
        if !matches!(h.value().name(), "h2" | "h3") {
            continue;
        }
        let heading = text(h);
        let lower = heading.to_lowercase();
        let mut caption = String::new();
        let mut body = vec![];
        let mut art = None;
        while let Some(el) = nodes.next_if(|e| !matches!(e.value().name(), "h2" | "h3")) {
            if el.value().name() == "img" {
                let alt = el.attr("alt").unwrap_or_default();
                if alt.starts_with("Banner") {
                    caption = clean(alt);
                } else if art.is_none()
                    && let Some(src) = el.attr("data-src").or_else(|| el.attr("src"))
                {
                    art = picture(url, src, "");
                }
            } else {
                let p = prose(el);
                if !p.is_empty() {
                    body.push(p);
                }
            }
        }
        if split_title(&heading).is_none()
            && matches!(lower.split_whitespace().next(), Some("songs" | "tracks" | "albums"))
        {
            album = lower.starts_with("albums");
            if !body.is_empty() {
                let section = if album { "Albums" } else { "Songs" };
                doc.section_intros.insert(section.into(), body.join("\n\n"));
            }
            continue;
        }
        if story && lower.starts_with("how this list") {
            doc.outro = body.join("\n\n");
            continue;
        }
        if story && caption.is_empty() {
            continue;
        }
        let label = caption
            .strip_prefix("Banner: ")
            .or_else(|| caption.strip_prefix("Banner saying Number "))
            .unwrap_or(&heading);
        let digits = label.bytes().take_while(u8::is_ascii_digit).count();
        let numbered = caption.starts_with("Banner saying") || label[digits..].starts_with(['.', ')', ':']);
        let rank = if numbered { label[..digits].parse::<u32>().ok() } else { None };
        let label = if rank.is_some() { label[digits..].trim_start_matches(['.', ')', ':', ' ']) } else { label };
        let pair = if caption.starts_with("Banner saying") {
            split_title(&heading).or_else(|| label.trim_end_matches('.').rsplit_once(" by ").map(|(t, a)| (a, t)))
        } else {
            split_title(label)
        };
        let Some((artist, name)) = pair else { continue };
        if !seen.insert((album, rank, artist.to_string(), name.to_string())) {
            continue;
        }
        let mut stop = entry(album, artist, name, rank);
        stop.section = if album { "Albums" } else { "Songs" }.into();
        stop.text = body.join("\n\n");
        stop.images.extend(art);
        doc.stops.push(stop);
        if doc.stops.len() > MAX_ENTRIES {
            return Err("Too many entries".into());
        }
    }
    if doc.stops.is_empty() {
        return Err("No artist and title headings found. Supply the entries as a guide file instead.".into());
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_image_and_opening_are_separate_from_reviews() {
        let url = address("https://example.org/page").unwrap();
        let mut doc = guide("Records".into(), &url);
        let raw = r#"<meta property="og:image" content="/front.jpg"><meta property="og:description" content="Standfirst">
            <header><p class="author-name">By Editor</p><time>Spring</time></header>
            <div class="pmc_list"><p>Opening <em>thoughts</em>.</p><p>More.</p>
            <h3>Written By</h3><p>Contributor</p>
            <ul class="pmc-fallback-list-items"><li><p>Duplicate review</p></li></ul></div><p>Sidebar</p>"#;
        gallery_intro(&mut doc, &Html::parse_document(raw), &url);
        assert_eq!(doc.cover.unwrap().src, "https://example.org/front.jpg");
        assert_eq!(doc.summary, "Standfirst");
        assert_eq!(doc.author, "Editor");
        assert_eq!(doc.subtitle, "Spring");
        assert_eq!(doc.intro, "Opening thoughts.\n\nMore.");
        assert_eq!(doc.outro, "Written by Contributor");
    }

    #[test]
    fn gallery_keeps_rank_credit_prose_and_art() {
        let html = r#"var pmcGalleryExports = {"galleryTitle":"Records","galleryCount":"1","gallery":[
            {"title":"One, Two, &#8216;Blue &amp; Gold&#8217;", "positionDisplay":1,
            "description":"<p>A <b>short</b> story.</p><p>Another.</p>","image":"/art.jpg","credit":"Studio"}
        ]}; otherScript();"#;
        let row = gallery(html).unwrap().unwrap().rows.remove(0);
        let s = gallery_entry(row, true, &address("https://example.org/page").unwrap()).unwrap();
        assert_eq!(s.rank, Some(1));
        assert!(s.item.album());
        assert_eq!(s.item.recording().artist, "One, Two");
        assert_eq!(s.item.recording().title, "Blue & Gold");
        assert_eq!(s.text, "A short story.\n\nAnother.");
        assert_eq!(s.images[0].src, "https://example.org/art.jpg");
        assert_eq!(s.images[0].credit, "Studio");
    }

    #[test]
    fn separate_countdowns_keep_order_and_skip_mobile_duplicates() {
        let song = r#"<h2 class="sm-crosshead__text">Singer</h2>
            <div class="sm-picture"><img alt="Banner saying Number 1 Example by Singer." src="/banner.png">
            <img src="/record.jpg"></div><p class="sm-text__text">Notes</p>"#;
        let page = format!(
            r#"<h1>Albums and songs</h1>
            <span class="sm-byline__author">By A Writer</span>
            <p class="sm-text__text"><b>Opener.</b><br><br>Second.</p>
            <h2 class="sm-crosshead__text">Duo - Brief</h2>
            <div class="sm-picture"><img alt="Banner: 1. Duo - Brief Name" src="/banner2.png"></div>
            <h2 class="sm-crosshead__text">Songs</h2><p class="sm-text__text">New section.</p>{song}{song}"#
        );
        let doc = headings(&page, &address("https://example.org/").unwrap(), None).unwrap();
        assert_eq!(doc.intro, "Opener.\n\nSecond.");
        assert_eq!(doc.author, "A Writer");
        assert_eq!(doc.section_intros["Songs"], "New section.");
        assert_eq!(doc.stops.len(), 2);
        assert!(doc.stops[0].item.album());
        assert_eq!(doc.stops[0].item.recording().title, "Brief Name");
        let song = &doc.stops[1];
        assert!(!song.item.album());
        assert_eq!(song.item.recording().title, "Example");
        assert_eq!(song.images[0].src, "https://example.org/record.jpg");
        assert_eq!(song.text, "Notes");
        assert_eq!((doc.stops[0].rank, song.rank), (Some(1), Some(1)));
    }

    #[test]
    fn generic_article_and_private_addresses() {
        let url = address("https://example.org/").unwrap();
        let doc = headings("<h1>Favourite tracks</h1><h2>23. Group – Title</h2><p>Words</p>", &url, None).unwrap();
        assert_eq!(doc.stops[0].rank, Some(23));
        assert!(!doc.stops[0].item.album());
        assert!(headings("<h1>Empty</h1>", &url, None).is_err());
        for bad in
            ["file:///home", "https://127.0.0.1/", "https://localhost/", "https://[::1]/", "https://a:b@example.org"]
        {
            assert!(address(bad).is_err());
        }
    }
}
