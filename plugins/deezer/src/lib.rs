//! Deezer for Trill: top tracks, related artists, discographies, album genres
//! and how popular each song on an album is. No key needed.

use serde_json::{Value, json};

const SERVICE: &str = "Deezer";

fn deezer(url: &str) -> Result<Option<Value>, String> {
    let v = get_json(url, 300)?;
    // Deezer answers 200 with {"error": …} for missing records and limits.
    if let Some(e) = v.as_ref().and_then(|v| v.get("error")) {
        return if e["code"].as_i64() == Some(800) { Ok(None) } else { Err(format!("Deezer: {}", e["message"].as_str().unwrap_or("error"))) };
    }
    Ok(v)
}

/// Deezer's id for an artist. Of the results named like the artist (or one
/// of the `aliases` Trill sends), the one with the most fans: Deezer can hold
/// a tiny namesake ("Korn", 108 fans) beside the band itself ("KoЯn").
/// Else the most popular result.
fn artist_id(input: &Value) -> Result<Option<i64>, String> {
    // The page Trill settled on before (see `by_songs`).
    if let Some(id) = input["artist_ids"]["deezer"].as_str().and_then(|id| id.parse().ok()) {
        return Ok(Some(id));
    }
    let name = input_text(input, "artist");
    let aliases: Vec<String> = input["aliases"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string).collect();
    let wanted: Vec<String> = std::iter::once(&name).chain(&aliases).map(|n| loose(n)).filter(|n| !n.is_empty()).collect();
    let mut first = None;
    let mut named: Option<(u64, i64)> = None;
    // Search by the artist's name and their first other name (a call may make
    // four requests): the page with the most fans is the one people mean.
    for q in std::iter::once(&name).chain(aliases.iter().take(1)) {
        let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=10", enc(q)))? else { continue };
        let hits = found["data"].as_array().cloned().unwrap_or_default();
        // Without an exact name, fall back to the top hit only when one name
        // contains the other ("Notorious B.I.G." for "The Notorious B.I.G."),
        // never to an unrelated artist: "Edvard Grieg" finds Schubert first.
        first = first.or_else(|| hits.first().filter(|a| a["name"].as_str().map(loose)
            .is_some_and(|n| !n.is_empty() && wanted.iter().any(|w| w.contains(&n) || n.contains(w.as_str())))).and_then(|a| a["id"].as_i64()));
        let best = hits.iter()
            .filter_map(|a| {
                let page = a["name"].as_str()?;
                let fans = a["nb_fan"].as_u64().unwrap_or(0);
                // Zoë isn't Zoé, however many more fans Zoé has.
                let accents = std::iter::once(&name).chain(&aliases).any(|n| fold(n) == fold(page));
                Some((weight(&loose(page), &wanted, if accents { fans.saturating_mul(1000) } else { fans })?, a["id"].as_i64()?))
            })
            .max_by_key(|a| a.0);
        named = named.max(best);
    }
    if let Some((_, id)) = named {
        return Ok(Some(id));
    }
    // Deezer files some composers under the surname alone ("Grieg" for
    // "Edvard Grieg", whose full name finds Schubert first): search by it and
    // take only a hit named exactly that, or exactly one of the names.
    let surname = name.split_whitespace().last().map(loose).unwrap_or_default();
    if surname.chars().count() >= 4 && !wanted.contains(&surname) {
        if let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=10", enc(&surname)))? {
            let best = found["data"].as_array().into_iter().flatten()
                .filter(|a| a["name"].as_str().map(loose).is_some_and(|n| n == surname || wanted.contains(&n)))
                .max_by_key(|a| a["nb_fan"].as_u64().unwrap_or(0))
                .and_then(|a| a["id"].as_i64());
            if best.is_some() {
                return Ok(best);
            }
        }
    }
    Ok(first)
}

/// How strongly a page's name and fans say it's one of the names wanted. One
/// that only differs by a leading "The" needs twenty times the fans: "Fugees"
/// is The Fugees, whatever a page called "The Fugees" holds.
fn weight(page: &str, wanted: &[String], fans: u64) -> Option<u64> {
    fn bare(n: &str) -> &str { n.strip_prefix("the ").unwrap_or(n) }
    if wanted.iter().any(|w| w == page) { return Some((fans + 1) * 20); }
    wanted.iter().any(|w| bare(w) == bare(page)).then_some(fans)
}

/// A name folded for comparison, without accents (Deezer has "Anais Mitchell"
/// for Anaïs Mitchell). In a Latin name, Cyrillic letters used for
/// their looks count as the letter they stand for ("KoЯn" is "Korn").
fn loose(name: &str) -> String {
    let latin = name.chars().any(|c| c.is_ascii_alphabetic());
    let name: String = name.to_lowercase().chars().map(|c| match c {
        'я' if latin => 'r',
        'и' if latin => 'n',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ŏ' | 'ő' | 'ø' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }).collect();
    fold(&name)
}

/// A song's title without brackets or a "- 2015 Remaster", folded.
fn song(title: &str) -> String {
    let cut = title.split(['(', '[']).next().filter(|t| !t.trim().is_empty()).unwrap_or(title);
    fold(cut.split(" - ").next().unwrap_or(cut))
}

/// Whether two artist names have a word in common ("Prince & The Revolution"
/// and "Prince"), or are the same but for spaces.
fn akin(a: &str, b: &str) -> bool {
    let (a, b) = (loose(a), loose(b));
    let words = |s: &str| s.split(' ').filter(|w| w.chars().count() >= 3 && !["the", "and", "his", "her", "with", "feat", "orchestra", "band"].contains(w)).map(str::to_string).collect::<Vec<_>>();
    let wb = words(&b);
    a.replace(' ', "") == b.replace(' ', "") || words(&a).iter().any(|w| wb.contains(w))
}

/// The page an artist's songs are on, for one whose name leads nowhere or to
/// the wrong page: renamed ("Lady Antebellum"), spelled another way ("Ke$ha"),
/// filed under the leader ("Prince & The Revolution") or sharing a name. Each
/// of three songs votes for the artists Deezer has it by.
fn page_by_songs(input: &Value) -> Result<Option<(i64, String)>, String> {
    let name = input_text(input, "artist");
    let titles: Vec<&str> = input["titles"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).take(3).collect();
    let mut votes: Vec<(usize, i64, String)> = Vec::new();
    for title in &titles {
        let Some(found) = deezer(&format!("https://api.deezer.com/search/track?q={}&limit=10", enc(&format!("{name} {title}"))))? else { continue };
        let mut seen = Vec::new();
        for hit in found["data"].as_array().into_iter().flatten() {
            let (Some(id), Some(by)) = (hit["artist"]["id"].as_i64(), hit["artist"]["name"].as_str()) else { continue };
            if seen.contains(&id) || hit["title"].as_str().map(song) != Some(song(title)) || ["karaoke", "tribute", "made famous"].iter().any(|w| by.to_lowercase().contains(w)) {
                continue;
            }
            seen.push(id);
            match votes.iter_mut().find(|v| v.1 == id) {
                Some(v) => v.0 += 1,
                None => votes.push((1, id, by.to_string())),
            }
        }
    }
    Ok(elect(&name, input["guest"].as_bool() == Some(true), votes))
}

/// The artist the songs agree on, if one stands out: two songs by someone with
/// a similar name (cover bands have most songs too), or all three by someone
/// whose name has nothing in common. Never that for a guest, whose songs are
/// on another artist's page.
fn elect(name: &str, guest: bool, votes: Vec<(usize, i64, String)>) -> Option<(i64, String)> {
    let (mut near, mut far): (Vec<_>, Vec<_>) = votes.into_iter().partition(|v| akin(name, &v.2));
    let same = |v: &(usize, i64, String)| loose(&v.2) == loose(name);
    near.sort_by_key(|v| std::cmp::Reverse((v.0, same(v))));
    if let Some(best) = near.first().filter(|v| v.0 >= 2) {
        let next = near.get(1).filter(|v| !same(best) || same(v)).map_or(0, |v| v.0);
        return (best.0 > next).then(|| (best.1, best.2.clone()));
    }
    far.sort_by_key(|v| std::cmp::Reverse(v.0));
    let next = far.get(1).map_or(0, |v| v.0);
    far.first().filter(|v| !guest && v.0 >= 3 && next <= 1).map(|v| (v.1, v.2.clone()))
}

fn top_tracks(input: &Value) -> Result<Value, String> {
    let (id, page) = if input["by_songs"].as_bool() == Some(true) {
        let Some((id, page)) = page_by_songs(input)? else { return Ok(Value::Null) };
        (id, page)
    } else {
        let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
        (id, String::new())
    };
    let Some(top) = deezer(&format!("https://api.deezer.com/artist/{id}/top?limit=40"))? else { return Ok(Value::Null) };
    let tracks: Vec<Value> = top["data"].as_array().into_iter().flatten().filter_map(|t| {
        Some(json!({"title": t["title"].as_str()?, "plays": t["rank"].as_u64(), "album": t["album"]["title"].as_str(), "explicit": t["explicit_lyrics"].as_bool()}))
    }).collect();
    Ok(if tracks.is_empty() { Value::Null } else { json!({"tracks": tracks, "artist_id": id.to_string(), "artist_name": page}) })
}

fn related(input: &Value) -> Result<Value, String> {
    let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/artist/{id}/related?limit=25"))? else { return Ok(Value::Null) };
    let names: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    Ok(if names.is_empty() { Value::Null } else { json!({"artists": names}) })
}

/// Deezer's id for an album by an artist (any artist for "Various Artists").
fn album_id(artist: &str, album: &str) -> Result<Option<i64>, String> {
    let various = artist.is_empty() || fold(artist) == "various artists";
    let q = if various { format!("album:\"{album}\"") } else { format!("artist:\"{artist}\" album:\"{album}\"") };
    let Some(found) = deezer(&format!("https://api.deezer.com/search/album?q={}&limit=10", enc(&q)))? else { return Ok(None) };
    let want = fold(album);
    Ok(found["data"].as_array().into_iter().flatten()
        .find(|a| a["title"].as_str().map(fold).as_deref() == Some(want.as_str())
            && (various || a["artist"]["name"].as_str().map(fold) == Some(fold(artist))))
        .and_then(|a| a["id"].as_i64()))
}

fn genres(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some(id) = album_id(&artist, &album)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/album/{id}"))? else { return Ok(Value::Null) };
    let names: Vec<&str> = v["genres"]["data"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str()).collect();
    Ok(if names.is_empty() { Value::Null } else { json!({"genres": names}) })
}

/// How popular each song on an album is: Deezer's rank for every track.
fn album_popularity(input: &Value) -> Result<Value, String> {
    let (artist, album) = (input_text(input, "artist"), input_text(input, "album"));
    if album.is_empty() {
        return Ok(Value::Null);
    }
    let Some(id) = album_id(&artist, &album)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/album/{id}/tracks?limit=200"))? else { return Ok(Value::Null) };
    let tracks: Vec<Value> = v["data"].as_array().into_iter().flatten().filter_map(|t| {
        Some(json!({"title": t["title"].as_str()?, "plays": t["rank"].as_u64()?, "disc": t["disk_number"].as_u64(), "track": t["track_position"].as_u64()}))
    }).collect();
    Ok(if tracks.is_empty() { Value::Null } else { json!({"tracks": tracks}) })
}

/// Artists whose names match a search, most popular first.
fn artist_search(input: &Value) -> Result<Value, String> {
    let q = input_text(input, "query");
    if q.trim().is_empty() {
        return Ok(Value::Null);
    }
    let Some(found) = deezer(&format!("https://api.deezer.com/search/artist?q={}&limit=12", enc(&q)))? else { return Ok(Value::Null) };
    let artists: Vec<Value> = found["data"].as_array().into_iter().flatten().filter_map(|a| {
        Some(json!({"name": a["name"].as_str()?, "image": a["picture_medium"].as_str(), "fans": a["nb_fan"].as_u64(), "url": a["link"].as_str()}))
    }).collect();
    Ok(if artists.is_empty() { Value::Null } else { json!({"artists": artists}) })
}

/// An artist's releases, newest first: albums, EPs, singles, compilations.
fn artist_albums(input: &Value) -> Result<Value, String> {
    let Some(id) = artist_id(input)? else { return Ok(Value::Null) };
    let Some(v) = deezer(&format!("https://api.deezer.com/artist/{id}/albums?limit=150"))? else { return Ok(Value::Null) };
    let albums: Vec<Value> = v["data"].as_array().into_iter().flatten().filter_map(|a| {
        Some(json!({
            "title": a["title"].as_str()?,
            "released": a["release_date"].as_str(),
            "type": match a["record_type"].as_str().unwrap_or("album") { "compile" => "compilation", t => t },
            "cover": a["cover_big"].as_str().or(a["cover_medium"].as_str()),
            "fans": a["fans"].as_u64(),
            "explicit": a["explicit_lyrics"].as_bool(),
            "url": a["link"].as_str(),
        }))
    }).collect();
    Ok(if albums.is_empty() { Value::Null } else { json!({"albums": albums}) })
}

fn run(input: Value) -> Result<Value, String> {
    match input["operation"].as_str().unwrap_or_default() {
        "top_tracks" => top_tracks(&input),
        "related_artists" => related(&input),
        "genres" => genres(&input),
        "album_popularity" => album_popularity(&input),
        "artist_albums" => artist_albums(&input),
        "artist_search" => artist_search(&input),
        _ => Err("Unknown Deezer operation".into()),
    }
}

include!("../../common/guest.rs");

#[cfg(test)]
mod tests {
    use super::*;

    fn elected(name: &str, votes: &[(usize, &str)]) -> Option<String> {
        elect(name, false, votes.iter().enumerate().map(|(i, v)| (v.0, i as i64, v.1.to_string())).collect()).map(|x| x.1)
    }

    #[test]
    fn songs_choose_the_page() {
        assert_eq!(elected("Prince & The Revolution", &[(1, "Ginuwine"), (3, "Prince")]).as_deref(), Some("Prince"));
        assert_eq!(elected("Years & Years", &[(3, "Olly Alexander"), (1, "Blank & Jones")]).as_deref(), Some("Olly Alexander"));
        assert_eq!(elected("Phil Spector", &[(3, "Studio Musicians"), (2, "Holly Day Singers")]), None);
        assert_eq!(elected("Dire Straits & Mark Knopfler", &[(2, "Mark Knopfler"), (2, "Dire Straits")]), None);
        assert_eq!(elected("Charles Mingus", &[(3, "Charlie Mingus"), (3, "Charles Mingus")]).as_deref(), Some("Charles Mingus"));
        assert_eq!(elected("Lady Antebellum", &[(3, "Tune Robbers"), (2, "Lady A")]).as_deref(), Some("Lady A"));
        assert_eq!(elect("Snoop Dogg", true, vec![(3, 763, "Dr. Dre".into())]), None);
        assert_eq!(loose("Anaïs Mitchell"), loose("Anais Mitchell"));
        assert_eq!(loose("BLØF"), "blof");
        let fugees = [loose("The Fugees")];
        assert!(weight("fugees", &fugees, 458_639) > weight("the fugees", &fugees, 68) && weight("the fugues", &fugees, 9).is_none());
        assert_eq!(elected("Stockholm", &[(1, "The Doors")]), None);
        assert!(akin("Ke$ha", "KE$HA") && !akin("The Band", "The Beatles"));
        assert_eq!(song("Purple Rain (2015 Paisley Park Remaster)"), song("Purple Rain - Live"));
    }
}
