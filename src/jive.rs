//! "Jive" menu API used by SqueezePlay (Touch, Radio, Controller) and menu-
//! driven apps (Squeezer, iPeng): `menu`, `browselibrary items`,
//! `trackinfo items`, `lyrics items` and `status ... menu:menu`. Every item
//! carries explicit actions that map back to commands we implement.

use crate::commands::{Args, FOLDER_ID_BASE};
use crate::library::books::hms;
use crate::library::query::{AlbumQuery, AlbumSort, ArtistQuery, TrackQuery, View};
use crate::library::{Kind, Library, TrackId};
use serde_json::{Map, Value, json};

fn go(params: Value) -> Value {
    json!({"cmd": ["browselibrary", "items"], "params": params})
}

fn pc(cmd: &str, mut params: Value) -> Value {
    params["cmd"] = json!(cmd);
    let mut a = json!({"cmd": ["playlistcontrol"], "params": params});
    if cmd == "load" {
        a["nextWindow"] = json!("nowPlaying");
    }
    a
}

fn playable(sel: Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("play".into(), pc("load", sel.clone()));
    m.insert("add".into(), pc("add", sel.clone()));
    m.insert("add-hold".into(), pc("insert", sel));
    m
}

fn bedtime(params: Value) -> Value {
    json!({"cmd": ["bedtime"], "params": params, "nextWindow": "nowPlaying"})
}

fn icon(name: &str) -> Value {
    json!(format!("icons/{name}.png"))
}

/// Internet artwork as Squeezebox controllers should ask for it: through our
/// `/imageproxy/`, as Lyrion does. SqueezePlay sends any `http…` icon to
/// mysqueezebox.com's (long gone) resizer, and can't speak modern HTTPS anyway.
/// The address is fully escaped so the only `.` is the one SqueezePlay puts its
/// size before (`image_300x300_m.jpg`).
pub fn remote_icon(url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        format!("/imageproxy/{}/image.jpg", percent_encoding::utf8_percent_encode(url, percent_encoding::NON_ALPHANUMERIC))
    } else {
        url.to_string()
    }
}

/// Christmas shows from 1 December to Twelfth Night (as in the web app).
fn christmas_season() -> bool {
    use chrono::Datelike;
    let d = chrono::Local::now();
    d.month() == 12 || (d.month() == 1 && d.day() <= 6)
}

/// The audiobook menu's entries (under Audiobooks, and the same list when
/// Audiobooks is opened from My Music).
fn book_entries() -> Vec<Value> {
    let mut out = vec![json!({"id": "sqBooksContinue", "text": "Continue listening", "weight": 10, "icon": icon("continue"),
        "actions": {"go": go(json!({"menu": 1, "mode": "inprogress"}))}})];
    out.push(json!({"id": "sqBedtime", "text": "Bedtime story", "weight": 15, "icon": icon("bedtime"), "actions": {"go": bedtime(json!({}))}}));
    for (id, text, w, ic, mut p) in [
        ("sqBooksAuthors", "Authors", 20, "artists", json!({"mode": "artists", "library_id": "audiobooks"})),
        ("sqBooksAll", "All books", 30, "audiobooks", json!({"mode": "albums", "library_id": "audiobooks"})),
        ("sqBooksNew", "Recently added", 40, "new", json!({"mode": "albums", "library_id": "audiobooks", "sort": "new"})),
    ] {
        p["menu"] = json!(1);
        out.push(json!({"id": id, "text": text, "weight": w, "icon": icon(ic), "actions": {"go": go(p)}}));
    }
    out
}

/// "Audiobooks" opened from My Music: the same entries as a list.
pub fn books_menu() -> Value {
    let items = book_entries();
    json!({"count": items.len(), "offset": 0, "item_loop": items, "window": {"text": "Audiobooks"}})
}

/// My Music is Lyrion's own `myMusic` node. SqueezePlay (Radio, Touch,
/// Controller) has a built-in My Music (with Switch Library in it) and files
/// the server's `myMusic` items into it; a node of our own made a second one.
pub const MUSIC_NODE: &str = "myMusic";

/// The home menu. My Music holds everything to play (music, Christmas in
/// season, media providers, podcasts, audiobooks and favourites). Ids are our own
/// (not Lyrion's) so controllers show these icons, not their built-in ones.
pub fn home_menu(bedtime: Option<Value>, plugins: &crate::plugins::Catalogue, rules: &[crate::parental::Profile]) -> Value {
    let favs = json!({"cmd": ["favorites", "items"], "params": {"menu": "favorites"}});
    let mut items = vec![
        json!({"node": "home", "id": MUSIC_NODE, "text": "My Music", "weight": 11, "isANode": 1, "icon": icon("mymusic")}),
        json!({"node": "home", "id": "sqBooks", "text": "Audiobooks", "weight": 12, "isANode": 1, "icon": icon("audiobooks")}),
        json!({"node": "home", "id": "sqFavorites", "text": "Favorites", "weight": 35, "icon": icon("favorites"), "actions": {"go": favs.clone()}}),
    ];
    items.extend(bedtime);
    if christmas_season() {
        items.push(json!({"node": MUSIC_NODE, "id": "christmas", "text": "Christmas!", "weight": 1, "icon": icon("christmas"),
            "actions": {"go": go(json!({"menu": 1, "mode": "christmas"}))}}));
    }
    for (id, text, w, ic, mut p) in [
        ("sqArtists", "Artists", 10, "artists", json!({"mode": "artists"})),
        ("sqAlbums", "Albums", 20, "albums", json!({"mode": "albums"})),
        ("sqGenres", "Genres", 30, "genres", json!({"mode": "genres"})),
        ("sqYears", "Years", 40, "years", json!({"mode": "years"})),
        ("sqNewMusic", "New Music", 50, "new", json!({"mode": "albums", "sort": "new"})),
        ("sqRandomAlbums", "Random Albums", 55, "random", json!({"mode": "albums", "sort": "random"})),
    ] {
        p["menu"] = json!(1);
        items.push(json!({"node": MUSIC_NODE, "id": id, "text": text, "weight": w, "icon": icon(ic), "actions": {"go": go(p)}}));
    }
    if crate::plugins::radio::available(plugins, rules) {
        items.push(json!({"node": MUSIC_NODE, "id": "sqRadio", "text": "Radio", "weight": 60, "icon": icon("radio"),
            "actions": {"go": {"cmd": ["radio", "items"], "params": {"menu": 1}}}}));
    }
    items.push(json!({"node": MUSIC_NODE, "id": "sqMusicBooks", "text": "Audiobooks", "weight": 70, "icon": icon("audiobooks"),
        "actions": {"go": go(json!({"menu": 1, "mode": "booksmenu"}))}}));
    items.push(json!({"node": MUSIC_NODE, "id": "sqMusicFavorites", "text": "Favorites", "weight": 75, "icon": icon("favorites"), "actions": {"go": favs}}));
    items.push(json!({
        "node": MUSIC_NODE, "id": "sqSearch", "text": "Search", "weight": 90, "icon": icon("search"),
        "input": {"len": 1, "processingPopup": {"text": "Searching"}, "help": {"text": "Search artists, albums and songs"}},
        "actions": {"go": go(json!({"menu": 1, "mode": "search", "search": "__TAGGEDINPUT__"}))}
    }));
    for mut it in book_entries() {
        it["node"] = json!("sqBooks");
        items.push(it);
    }
    json!({"count": items.len(), "offset": 0, "item_loop": items})
}

pub const BEDTIME_MENU_ID: &str = "sqCurrentBedtime";

pub fn bedtime_menu_item(current_book: Option<&crate::library::AlbumInfo>) -> Value {
    let (text, action) = if let Some(book) = current_book {
        (format!("Start Bedtime Book: {}", book.title), bedtime(json!({})))
    } else {
        ("Choose a bedtime book".into(), go(json!({"menu": 1, "mode": "booksmenu"})))
    };
    json!({"node": MUSIC_NODE, "id": BEDTIME_MENU_ID, "text": text, "weight": 0,
        "icon": icon("bedtime"), "actions": {"go": action}})
}

fn window(menustyle: &str, text: &str) -> Value {
    json!({"menustyle": menustyle, "text": text})
}

fn textkey(sort: &str) -> String {
    sort.chars().next().map(|c| c.to_ascii_uppercase().to_string()).unwrap_or_default()
}

/// `browselibrary items <start> <count> mode:... [artist_id: album_id: genre_id: year: folder_id: search: library_id:]`
pub fn browselibrary(lib: &Library, v: Option<&View>, player: Option<&str>, a: &Args) -> Value {
    let start = a.num(2, 0);
    let count = a.num(3, 100);
    let mode = a.tag("mode").unwrap_or("artists");
    let kind = if matches!(a.tag("library_id"), Some("audiobooks")) { Kind::Audiobook } else { Kind::Music };
    let lid = |p: &mut Value| {
        if kind == Kind::Audiobook {
            p["library_id"] = json!("audiobooks");
        }
    };
    let artist = a.tag_u32("artist_id");
    let genre = a.tag_u32("genre_id");
    let year: Option<u16> = a.tag("year").and_then(|y| y.parse().ok());
    let search = a.tag("search");
    let (total, items, win): (usize, Vec<Value>, Value) = match mode {
        "artists" => {
            // Music: album artists, not everyone on every track (as Lyrion's apps default to).
            let album_artists = kind == Kind::Music && search.is_none() && genre.is_none();
            let (total, rows) = lib.artists(v, &ArtistQuery { kind: Some(kind), search, genre, album_artists, ..Default::default() }, start, count);
            let items = rows
                .iter()
                .map(|ar| {
                    let mut sel = json!({"artist_id": ar.id.to_string()});
                    if let Some(g) = genre {
                        sel["genre_id"] = json!(g.to_string());
                    }
                    let mut p = sel.clone();
                    p["menu"] = json!(1);
                    p["mode"] = json!("albums");
                    lid(&mut p);
                    let mut acts = if kind == Kind::Music { playable(sel) } else { Map::new() };
                    acts.insert("go".into(), go(p));
                    json!({"text": ar.name, "textkey": textkey(&ar.sort), "actions": acts})
                })
                .collect();
            (total, items, window("", if kind == Kind::Audiobook { "Authors" } else { "Artists" }))
        }
        "booksmenu" => return books_menu(),
        // Artists like this one, from the library itself (and any similar
        // artists already fetched online).
        "similar" => {
            let id = artist.unwrap_or(0);
            let online = crate::toplists::cached_related(lib, id);
            let found: Vec<_> = crate::similar::similar(lib, id, &online, 30)
                .into_iter()
                .filter(|s| v.is_none() || lib.tracks(v, &TrackQuery { artist: Some(s.artist_id), kind: Some(Kind::Music), ..Default::default() }, 0, 0).0 > 0)
                .collect();
            let total = found.len();
            let items = found.iter().skip(start).take(count).map(|s| {
                let sel = json!({"artist_id": s.artist_id.to_string()});
                let mut p = sel.clone();
                p["menu"] = json!(1);
                p["mode"] = json!("albums");
                let mut acts = playable(sel);
                acts.insert("go".into(), go(p));
                json!({"text": format!("{}\n{}", s.name, s.why.first().cloned().unwrap_or_default()), "actions": acts})
            }).collect();
            (total, items, window("", "Similar artists"))
        }
        "christmas" => {
            // The two mixes, then the albums.
            let mix = |mode: &str| json!({"cmd": ["christmas", "play"], "params": {"mode": mode}, "nextWindow": "nowPlaying"});
            let mut all = vec![
                json!({"text": "Play a Christmas mix", "style": "itemplay", "icon": icon("random"), "actions": {"go": mix("mix"), "play": mix("mix")}}),
                json!({"text": "Play the best of Christmas", "style": "itemplay", "icon": icon("best"), "actions": {"go": mix("best"), "play": mix("best")}}),
            ];
            let (albums, _, _) = crate::commands::christmas_albums(lib, v);
            all.extend(albums.iter().map(|al| {
                let sel = json!({"album_id": al.id.to_string()});
                let mut p = sel.clone();
                p["menu"] = json!(1);
                p["mode"] = json!("tracks");
                let mut acts = playable(sel);
                acts.insert("go".into(), go(p));
                let mut it = json!({"text": format!("{}\n{}", al.title, al.artist), "actions": acts});
                if let Some(t) = al.art_track {
                    it["icon-id"] = json!(t.to_string());
                }
                it
            }));
            let total = all.len();
            let items = all.into_iter().skip(start).take(count).collect();
            (total, items, window("album", "Christmas!"))
        }
        "albums" => {
            let sort = match a.tag("sort") {
                Some("new") => AlbumSort::New,
                Some("random") => AlbumSort::Random,
                Some("artistalbum") => AlbumSort::Artist,
                Some("yearalbum") => AlbumSort::Year,
                _ => {
                    if artist.is_some() && kind == Kind::Music { AlbumSort::Year } else { AlbumSort::Title }
                }
            };
            let count = if a.tag("sort") == Some("new") { count.min(100) } else { count };
            // An artist's albums start with their top tracks and similar
            // artists (as items in the list, not a submenu).
            let extras: Vec<Value> = match artist.filter(|_| kind == Kind::Music && search.is_none() && genre.is_none() && year.is_none()) {
                Some(id) => vec![
                    json!({"text": "Top tracks", "icon": icon("best"), "actions": {"go": go(json!({"menu": 1, "mode": "toptracks", "artist_id": id.to_string()}))}}),
                    json!({"text": "Similar artists", "icon": icon("artists"), "actions": {"go": go(json!({"menu": 1, "mode": "similar", "artist_id": id.to_string()}))}}),
                ],
                None => Vec::new(),
            };
            let extra_total = extras.len();
            let shown: Vec<Value> = extras.into_iter().skip(start).take(count).collect();
            let (total, rows) = lib.albums(v, &AlbumQuery { kind: Some(kind), search, artist, genre, year, sort, ..Default::default() }, start.saturating_sub(extra_total), count - shown.len());
            let total = total + extra_total;
            let items = shown.into_iter().chain(rows
                .iter()
                .map(|al| {
                    let sel = json!({"album_id": al.id.to_string()});
                    let mut p = sel.clone();
                    p["menu"] = json!(1);
                    p["mode"] = json!(if al.kind == Kind::Audiobook { "book" } else { "tracks" });
                    // From an artist to a compilation (or someone else's
                    // album) they're on: just their songs, with a way to all.
                    if let Some(id) = artist
                        && al.artist_id != Some(id)
                        && al.kind.is_music()
                    {
                        p["artist_id"] = json!(id.to_string());
                    }
                    let mut acts = playable(sel);
                    acts.insert("go".into(), go(p));
                    let mut it = json!({"text": format!("{}\n{}", al.title, al.artist), "actions": acts, "textkey": textkey(&al.sort)});
                    if let Some(t) = al.art_track {
                        it["icon-id"] = json!(t.to_string());
                    }
                    it
                }))
                .collect();
            (total, items, window("album", if kind == Kind::Audiobook { "Books" } else { "Albums" }))
        }
        "genres" => {
            let (total, rows) = lib.genres(v, search, start, count);
            let items = rows
                .iter()
                .map(|(id, name)| {
                    let sel = json!({"genre_id": id.to_string()});
                    let mut p = sel.clone();
                    p["menu"] = json!(1);
                    p["mode"] = json!("artists");
                    let mut acts = playable(sel);
                    acts.insert("go".into(), go(p));
                    json!({"text": name, "actions": acts})
                })
                .collect();
            (total, items, window("", "Genres"))
        }
        "years" => {
            let ys = lib.years(v);
            let total = ys.len();
            let items = ys
                .iter()
                .skip(start)
                .take(count)
                .map(|y| {
                    let sel = json!({"year": y.to_string()});
                    let mut p = sel.clone();
                    p["menu"] = json!(1);
                    p["mode"] = json!("albums");
                    let mut acts = playable(sel);
                    acts.insert("go".into(), go(p));
                    json!({"text": if *y == 0 { "Unknown".to_string() } else { y.to_string() }, "actions": acts})
                })
                .collect();
            (total, items, window("", "Years"))
        }
        "tracks" => {
            let album = a.tag_u32("album_id");
            // One artist's songs on an album (a compilation they're on):
            // "All songs" comes first, to see the rest.
            let filtered = album.and(artist);
            let all_songs: Option<Value> = filtered.and_then(|_| {
                let al = album?;
                let whole = lib.tracks(v, &TrackQuery { album: Some(al), ..Default::default() }, 0, 0).0;
                let mine = lib.tracks(v, &TrackQuery { album: Some(al), artist, ..Default::default() }, 0, 0).0;
                (mine < whole).then(|| json!({"text": format!("All {whole} songs on this album"), "icon": icon("albums"),
                    "actions": {"go": go(json!({"menu": 1, "mode": "tracks", "album_id": al.to_string()}))}}))
            });
            let shift = all_songs.is_some() as usize;
            let head: Vec<Value> = all_songs.into_iter().skip(start).take(count).collect();
            let (total, rows) = lib.tracks(
                v,
                &TrackQuery { kind: if album.is_some() { None } else { Some(kind) }, album, artist, genre, year, search, ..Default::default() },
                start.saturating_sub(shift),
                count - head.len(),
            );
            let total = total + shift;
            // Where each song is in the whole album, to play the album from it.
            let order: Vec<TrackId> = album.map(|al| lib.album_track_ids(al)).unwrap_or_default();
            let album_artist = album.and_then(|al| lib.album(al)).and_then(|al| al.artist_id);
            let items = head.into_iter().chain(rows
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let sel = json!({"track_id": t.id.to_string()});
                    let index = order.iter().position(|x| *x == t.id).unwrap_or(start + i);
                    let play_sel = match album {
                        Some(al) => json!({"album_id": al.to_string(), "play_index": index, "restart": 1}),
                        None => sel.clone(),
                    };
                    let mut text = if t.track_no > 0 { format!("{}. {}", t.track_no, t.title) } else { t.title.clone() };
                    // Songs by someone other than the album's artist say who, on a second line.
                    if let Some((id, name)) = t.artists.first()
                        && (album_artist != Some(*id) || filtered.is_some())
                        && album.is_some()
                        && t.kind.is_music()
                    {
                        text = format!("{text}\n{name}");
                    }
                    let mut acts = Map::new();
                    acts.insert("go".into(), pc("load", play_sel.clone()));
                    acts.insert("play".into(), pc("load", play_sel));
                    acts.insert("add".into(), pc("add", sel.clone()));
                    acts.insert("add-hold".into(), pc("insert", sel));
                    json!({"text": text, "icon-id": t.id.to_string(), "style": "itemplay", "actions": acts})
                }))
                .collect();
            let is_book = album.and_then(|a| lib.album(a)).map(|a| a.kind == Kind::Audiobook).unwrap_or(false);
            (total, items, window("", if is_book { "Chapters" } else { "Songs" }))
        }
        "book" => book_menu(lib, player, a.tag_u32("album_id").unwrap_or(0)),
        "booknights" => book_nights(lib, player, a.tag_u32("album_id").unwrap_or(0)),
        "inprogress" => {
            let rows = player.map(|p| lib.books_in_progress(p)).unwrap_or_default();
            let items: Vec<Value> = rows
                .iter()
                .filter_map(|pr| {
                    let al = lib.album(pr.album_id)?;
                    if v.is_some() && !lib.album_track_ids(al.id).iter().any(|t| v.map(|v| v.tracks.get(*t)).unwrap_or(true)) {
                        return None;
                    }
                    let mut acts = Map::new();
                    acts.insert("go".into(), go(json!({"menu": 1, "mode": "book", "album_id": al.id.to_string()})));
                    acts.insert("play".into(), pc("load", json!({"album_id": al.id.to_string()})));
                    let mut it = json!({"text": format!("{}\n{} of {}", al.title, hms(pr.book_ms), hms(pr.total_ms)), "actions": acts});
                    if let Some(t) = al.art_track {
                        it["icon-id"] = json!(t.to_string());
                    }
                    Some(it)
                })
                .collect();
            (items.len(), items, window("album", "Continue listening"))
        }
        "filesystem" => {
            let folder = a.tag_u32("folder_id").filter(|f| *f >= FOLDER_ID_BASE).map(|f| f - FOLDER_ID_BASE);
            let roots = lib.roots(kind);
            let dirs = match folder {
                Some(d) => lib.dir_children(d),
                None if roots.len() == 1 => lib.dir_children(roots[0].id),
                None => roots.clone(),
            };
            let tdir = folder.or_else(|| if roots.len() == 1 { Some(roots[0].id) } else { None });
            let mut all: Vec<Value> = dirs
                .iter()
                .map(|d| {
                    let fid = (d.id + FOLDER_ID_BASE).to_string();
                    let mut acts = playable(json!({"folder_id": fid}));
                    acts.insert("go".into(), go(json!({"menu": 1, "mode": "filesystem", "folder_id": fid})));
                    json!({"text": d.name, "actions": acts})
                })
                .collect();
            if let Some(d) = tdir {
                let ids: Vec<TrackId> = lib.dir_track_ids(d).into_iter().filter(|t| v.map(|v| v.tracks.get(*t)).unwrap_or(true)).collect();
                for t in lib.tracks_info(&ids) {
                    let sel = json!({"track_id": t.id.to_string()});
                    all.push(json!({"text": t.title, "icon-id": t.id.to_string(), "style": "itemplay",
                        "actions": {"go": pc("load", sel.clone()), "play": pc("load", sel.clone()), "add": pc("add", sel.clone()), "add-hold": pc("insert", sel)}}));
                }
            }
            let total = all.len();
            (total, all.into_iter().skip(start).take(count).collect(), window("", "Music Folder"))
        }
        "search" => {
            let term = search.unwrap_or("");
            let mut all = Vec::new();
            let (nar, _) = lib.artists(v, &ArtistQuery { kind: Some(Kind::Music), search: Some(term), ..Default::default() }, 0, 0);
            let (nal, _) = lib.albums(v, &AlbumQuery { kind: Some(Kind::Music), search: Some(term), ..Default::default() }, 0, 0);
            let (ntr, _) = lib.tracks(v, &TrackQuery { kind: Some(Kind::Music), search: Some(term), ..Default::default() }, 0, 0);
            let (nbk, _) = lib.albums(v, &AlbumQuery { kind: Some(Kind::Audiobook), search: Some(term), ..Default::default() }, 0, 0);
            if nar > 0 {
                all.push(json!({"text": format!("Artists ({nar})"), "actions": {"go": go(json!({"menu": 1, "mode": "artists", "search": term}))}}));
            }
            if nal > 0 {
                all.push(json!({"text": format!("Albums ({nal})"), "actions": {"go": go(json!({"menu": 1, "mode": "albums", "search": term}))}}));
            }
            if ntr > 0 {
                all.push(json!({"text": format!("Songs ({ntr})"), "actions": {"go": go(json!({"menu": 1, "mode": "tracks", "search": term}))}}));
            }
            if nbk > 0 {
                all.push(json!({"text": format!("Audiobooks ({nbk})"), "actions": {"go": go(json!({"menu": 1, "mode": "albums", "library_id": "audiobooks", "search": term}))}}));
            }
            if all.is_empty() {
                all.push(json!({"text": "No matches", "style": "itemNoAction"}));
            }
            (all.len(), all, window("", "Search"))
        }
        _ => (0, vec![], Value::Null),
    };
    if kind == Kind::Audiobook && matches!(mode, "albums" | "artists") && total == 0 && start == 0 && count > 0 {
        let text = if v.is_some() { "No audiobooks available under the current rules" } else { "No audiobooks available" };
        return json!({"count": 1, "offset": 0, "item_loop": [{"text": text, "style": "itemNoAction"}], "window": win});
    }
    json!({"count": total, "offset": start, "item_loop": items, "window": win})
}

/// A book's menu: bedtime, continue, start over, chapters, earlier listening.
fn book_menu(lib: &Library, player: Option<&str>, album: u32) -> (usize, Vec<Value>, Value) {
    let Some(al) = lib.album(album) else { return (0, vec![], Value::Null) };
    let id = al.id.to_string();
    let progress = player.and_then(|p| lib.book_progress(p, album));
    let mut items = vec![json!({"text": "Bedtime story", "style": "itemplay", "actions": {"go": bedtime(json!({"album_id": id}))}})];
    if player.and_then(|p| lib.bedtime_book(p)) == Some(album) {
        items.push(json!({"text": "Current bedtime book", "style": "itemNoAction"}));
    } else {
        items.push(json!({"text": "Make this my bedtime book", "actions": {"go": {"cmd": ["bedtime", "select"],
            "params": {"album_id": id}, "nextWindow": "parent"}}}));
    }
    match &progress {
        Some(p) if p.book_ms > 0 => {
            items.push(json!({"text": format!("Continue from {}", hms(p.book_ms)), "style": "itemplay", "actions": {"go": pc("load", json!({"album_id": id}))}}));
            items.push(json!({"text": "Start from the beginning", "style": "itemplay", "actions": {"go": pc("load", json!({"album_id": id, "restart": 1}))}}));
        }
        _ => items.push(json!({"text": "Play from the beginning", "style": "itemplay", "actions": {"go": pc("load", json!({"album_id": id, "restart": 1}))}})),
    }
    items.push(json!({"text": "Chapters", "actions": {"go": go(json!({"menu": 1, "mode": "tracks", "album_id": id}))}}));
    if player.map(|p| !lib.book_sessions(p, album, 1).is_empty()).unwrap_or(false) {
        items.push(json!({"text": "Earlier listening", "actions": {"go": go(json!({"menu": 1, "mode": "booknights", "album_id": id}))}}));
    }
    items.push(json!({"text": format!("{}, {}", al.artist, hms(al.duration_ms as u64)), "style": "itemNoAction"}));
    let n = items.len();
    (n, items, window("", &al.title))
}

fn book_nights(lib: &Library, player: Option<&str>, album: u32) -> (usize, Vec<Value>, Value) {
    let Some(p) = player else { return (0, vec![], Value::Null) };
    let items: Vec<Value> = lib
        .book_sessions(p, album, 14)
        .iter()
        .map(|s| {
            let when = chrono::DateTime::from_timestamp(s.started, 0)
                .map(|d| d.with_timezone(&chrono::Local).format("%a %e %b, %H:%M").to_string())
                .unwrap_or_default();
            json!({
                "text": format!("{when}: {} to {}", hms(s.start_ms), hms(s.end_ms)),
                "style": "itemplay",
                // Plays on from where that session ended (a bedtime story in the evening).
                "actions": {"go": pc("load", json!({"album_id": album.to_string(), "from_ms": s.end_ms.to_string()}))}
            })
        })
        .collect();
    (items.len(), items, window("", "Earlier listening"))
}

/// Give a list's playable items the Radio's + menu ("more") and preset
/// buttons. SqueezePlay looks for these on the item, then on the list's `base`
/// with the item's `params`, so each item only has to say what it is.
pub fn with_context_menus(mut menu: Value) -> Value {
    let mut any = false;
    for item in menu["item_loop"].as_array_mut().into_iter().flatten() {
        if item.get("params").is_none() && let Some(params) = selection(item) {
            item["params"] = params;
        }
        any |= item.get("params").is_some();
    }
    if any && menu.get("base").is_none() {
        menu["base"] = json!({"actions": context_actions()});
    }
    menu
}

/// What an item is, from its "add to queue" action.
fn selection(item: &Value) -> Option<Value> {
    let add = &item["actions"]["add"];
    match add["cmd"][0].as_str()? {
        "playlistcontrol" => {
            let mut params = add["params"].as_object()?.clone();
            params.remove("cmd");
            params.remove("menu");
            Some(Value::Object(params))
        }
        "playlist" => Some(json!({"url": add["cmd"][2], "title": add["cmd"][3]})),
        crate::plugins::APPLE_PODCASTS => {
            let title = item["text"].as_str()?.lines().next()?;
            Some(json!({"url": format!("podcast:ep:{}", add["params"]["id"].as_str()?), "title": title}))
        }
        _ => None,
    }
}

fn context_actions() -> Map<String, Value> {
    let mut actions = Map::new();
    actions.insert("more".into(), json!({"cmd": ["contextmenu"], "itemsParams": "params",
        "params": {"menu": 1}, "window": {"isContextMenu": 1}}));
    for n in 1..=6 {
        actions.insert(format!("set-preset-{n}"), json!({"cmd": ["jivefavorites", "set_preset"],
            "itemsParams": "params", "params": {"key": n.to_string()}}));
    }
    actions
}

/// The + menu for something. `sel` picks it out for `playlistcontrol`;
/// streams have none and are queued by address. `favorite` is its title,
/// address and whether it's already saved (None: it can't be a favourite).
pub fn context_menu(title: &str, sel: Option<Value>, favorite: Option<(&str, bool)>) -> Value {
    let queue = |cmd: &str| {
        let mut act = match (&sel, favorite) {
            (Some(sel), _) => pc(cmd, sel.clone()),
            (None, Some((url, _))) => json!({"cmd": ["playlist", cmd, url, title]}),
            (None, None) => return None,
        };
        // Close the menu again; the Radio shows a blank window otherwise.
        act["nextWindow"] = json!("parent");
        Some(act)
    };
    let mut items = Vec::new();
    for (text, cmd) in [("Play next", "insert"), ("Add to queue", "add")] {
        if let Some(act) = queue(cmd) {
            items.push(json!({"text": text, "actions": {"go": act}}));
        }
    }
    if let Some((url, saved)) = favorite {
        let (text, cmd) = if saved { ("Remove from Favorites", "delete") } else { ("Add to Favorites", "add") };
        items.push(json!({"text": text, "actions": {"go": {"cmd": ["favorites", cmd],
            "params": {"url": url, "title": title}, "nextWindow": "parent"}}}));
    }
    json!({"count": items.len(), "offset": 0, "item_loop": items, "window": window("", title)})
}

/// A menu that only says something, such as why there's nothing to choose.
pub fn message_menu(text: &str) -> Value {
    json!({"count": 1, "offset": 0, "item_loop": [{"text": text, "style": "itemNoAction"}]})
}

/// `trackinfo items ... track_id:` -- the context ("more") menu for a song.
pub fn trackinfo(lib: &Library, track: TrackId, saved: bool) -> Value {
    let Some(t) = lib.track(track) else { return json!({"count": 0, "item_loop": []}) };
    let url = crate::fields::track_url(&t.path);
    let mut menu = context_menu(&t.title, Some(json!({"track_id": t.id.to_string()})), Some((&url, saved)));
    let Some(items) = menu["item_loop"].as_array_mut() else { return menu };
    if t.lyrics || t.kind == Kind::Music {
        items.push(json!({"text": "Lyrics", "actions": {"go": {"cmd": ["lyrics", "items"], "params": {"track_id": t.id.to_string(), "menu": 1}}}}));
    }
    if let Some(al) = t.album_id {
        items.push(json!({"text": format!("Album: {}", t.album), "actions": {"go": go(json!({"menu": 1, "mode": "tracks", "album_id": al.to_string()}))}}));
    }
    for (id, name) in &t.artists {
        items.push(json!({"text": format!("Artist: {name}"), "actions": {"go": go(json!({"menu": 1, "mode": "albums", "artist_id": id.to_string()}))}}));
    }
    menu["count"] = json!(items.len());
    menu
}

/// One menu item per lyric line, so any screen can show them.
pub fn lyrics_items(title: &str, plain: Option<&str>) -> Value {
    let items: Vec<Value> = match plain {
        Some(text) => text.lines().map(|l| json!({"text": if l.is_empty() { " " } else { l }, "style": "itemNoAction"})).collect(),
        None => vec![json!({"text": "No lyrics found for this song", "style": "itemNoAction"})],
    };
    json!({"count": items.len(), "offset": 0, "item_loop": items, "window": window("", &format!("Lyrics: {title}"))})
}

/// Convert a standard status result into the Jive `menu:menu` shape.
pub fn status_menu(mut st: Value, lib: &Library) -> Value {
    let Some(obj) = st.as_object_mut() else { return st };
    let list = obj.remove("playlist_loop").and_then(|v| if let Value::Array(a) = v { Some(a) } else { None }).unwrap_or_default();
    let offset = list.first().and_then(|i| i.get("playlist index")).and_then(|v| v.as_u64()).unwrap_or(0);
    let ids: Vec<u32> = list.iter().filter_map(|it| it.get("id").and_then(|v| v.as_u64()).map(|x| x as u32)).collect();
    let infos: std::collections::HashMap<u32, crate::library::TrackInfo> = lib.tracks_info(&ids).into_iter().map(|t| (t.id, t)).collect();
    let items: Vec<Value> = list
        .into_iter()
        .map(|it| {
            let id = it.get("id").cloned().unwrap_or(Value::Null);
            let idx = it.get("playlist index").cloned().unwrap_or(json!(0));
            let tinfo = id.as_u64().and_then(|x| infos.get(&(x as u32)));
            let field = |k: &str| it.get(k).and_then(|t| t.as_str()).unwrap_or("").to_string();
            let (title, artist, album) = match tinfo {
                Some(t) => (t.title.clone(), t.artist_names(), t.album.clone()),
                // Radio and podcasts: the song/programme the status already worked out.
                None => (field("title"), field("artist"), field("album")),
            };
            let mut m = json!({
                "text": format!("{title}\n{artist}\n{album}"),
                "track": title, "artist": artist, "album": album,
                "params": {"playlist_index": idx},
                "style": "itemplay", "trackType": if tinfo.is_some() { "local" } else { "radio" },
            });
            if let Some(t) = tinfo {
                m["params"]["track_id"] = id;
                m["icon-id"] = json!(t.id.to_string());
                m["duration"] = json!(t.duration_ms as f64 / 1000.0);
            } else {
                // Internet artwork: apps show `icon` as-is (LMS does the same).
                if let Some(art) = it.get("artwork_url").and_then(|a| a.as_str()) {
                    m["icon"] = json!(remote_icon(art));
                }
                m["remote"] = json!(1);
                if let Some(pg) = it.get("programme") {
                    m["remote_title"] = pg["station"].clone();
                }
            }
            m
        })
        .collect();
    obj.insert("count".into(), json!(obj.get("playlist_tracks").cloned().unwrap_or(json!(0))));
    obj.insert("offset".into(), json!(offset));
    let mut base = json!({
        "go": {"cmd": ["playlist", "jump"], "itemsParams": "params", "nextWindow": "nowPlaying"},
        "play": {"cmd": ["playlist", "jump"], "itemsParams": "params", "nextWindow": "nowPlaying"},
        "delete": {"cmd": ["playlist", "delete"], "itemsParams": "params"},
    });
    base.as_object_mut().unwrap().extend(context_actions());
    obj.insert("base".into(), json!({"actions": base}));
    obj.insert("item_loop".into(), Value::Array(items));
    st
}
