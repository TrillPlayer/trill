//! A Wyoming client: speech from a Piper (or other Wyoming) server.
//!
//! Each message is a line of JSON, then `data_length` bytes of JSON and
//! `payload_length` bytes of audio if the line says so.

use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const MAX_LINE: u64 = 64 << 10;
const MAX_DATA: usize = 8 << 20;
const MAX_PAYLOAD: usize = 1 << 20;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct VoiceInfo {
    pub name: String,
    pub description: String,
    /// Piper has it on disk. It downloads others when they are first used.
    pub installed: bool,
    pub languages: Vec<String>,
    pub speakers: Vec<String>,
}

struct Event {
    kind: String,
    data: Value,
    payload: Vec<u8>,
}

struct Link {
    stream: BufReader<TcpStream>,
    address: String,
}

impl Link {
    async fn open(address: &str) -> Result<Link, String> {
        let gone = || format!("Trill can't reach Piper at {address}. Check that it's running.");
        let stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(address)).await
            .map_err(|_| gone())?.map_err(|_| gone())?;
        Ok(Link { stream: BufReader::new(stream), address: address.into() })
    }

    async fn send(&mut self, kind: &str, data: Value) -> Result<(), String> {
        let mut line = json!({"type": kind, "data": data}).to_string();
        line.push('\n');
        self.stream.get_mut().write_all(line.as_bytes()).await.map_err(|_| self.dropped())
    }

    fn dropped(&self) -> String {
        format!("Piper at {} closed the connection", self.address)
    }

    async fn next(&mut self) -> Result<Event, String> {
        let odd = || format!("{} didn't answer like a Wyoming server", self.address);
        let mut line = vec![];
        let n = (&mut self.stream).take(MAX_LINE).read_until(b'\n', &mut line).await.map_err(|_| odd())?;
        if n == 0 { return Err(self.dropped()); }
        let head: Value = serde_json::from_slice(&line).map_err(|_| odd())?;
        let kind = head["type"].as_str().ok_or_else(odd)?.to_string();
        let size = |key: &str, max: usize| match head[key].as_u64().unwrap_or(0) as usize {
            n if n <= max => Ok(n),
            _ => Err(odd()),
        };
        let (data_len, payload_len) = (size("data_length", MAX_DATA)?, size("payload_length", MAX_PAYLOAD)?);
        let mut data = vec![0; data_len];
        let mut payload = vec![0; payload_len];
        self.stream.read_exact(&mut data).await.map_err(|_| self.dropped())?;
        self.stream.read_exact(&mut payload).await.map_err(|_| self.dropped())?;
        let data = if data.is_empty() { head["data"].clone() } else { serde_json::from_slice(&data).map_err(|_| odd())? };
        if kind == "error" {
            let said = data["text"].as_str().unwrap_or("something went wrong").chars().take(200).collect::<String>();
            // How Wyoming's Piper reports its speech program not starting.
            if data["code"] == "FileNotFoundError" { return Err("Piper couldn't start that voice. Its own log says why; restarting it may help.".into()); }
            return Err(format!("Piper: {said}"));
        }
        Ok(Event { kind, data, payload })
    }
}

/// The voices a server offers, by language then name.
pub async fn voices(address: &str) -> Result<Vec<VoiceInfo>, String> {
    let work = async {
        let mut link = Link::open(address).await?;
        link.send("describe", json!({})).await?;
        loop {
            let event = link.next().await?;
            if event.kind == "info" { return Ok::<_, String>(parse_voices(&event.data)); }
        }
    };
    let voices = tokio::time::timeout(Duration::from_secs(10), work).await
        .map_err(|_| format!("Piper at {address} didn't answer"))??;
    if voices.is_empty() { return Err(format!("{address} has no voices: is it a speech server?")); }
    Ok(voices)
}

fn parse_voices(info: &Value) -> Vec<VoiceInfo> {
    let text = |v: &Value| v.as_str().unwrap_or_default().chars().take(200).collect::<String>();
    let list = |v: &Value, key: &str| -> Vec<String> {
        v.as_array().into_iter().flatten().take(1000).map(|x| text(if key.is_empty() { x } else { &x[key] })).filter(|s| !s.is_empty()).collect()
    };
    let mut voices: Vec<VoiceInfo> = info["tts"].as_array().into_iter().flatten()
        .flat_map(|program| program["voices"].as_array().into_iter().flatten())
        .take(2000)
        .map(|v| VoiceInfo {
            name: text(&v["name"]), description: text(&v["description"]), installed: v["installed"].as_bool().unwrap_or(true),
            languages: list(&v["languages"], ""), speakers: list(&v["speakers"], "name"),
        })
        .filter(|v| !v.name.is_empty())
        .collect();
    voices.sort_by(|a, b| (&a.languages, &a.name).cmp(&(&b.languages, &b.name)));
    voices
}

/// Speak `text`, as a WAV file. `voice` and `speaker` empty: the server's own choice.
pub async fn speak(address: &str, text: &str, voice: &str, speaker: &str) -> Result<Vec<u8>, String> {
    let work = async {
        let mut link = Link::open(address).await?;
        let mut data = json!({"text": text});
        if !voice.is_empty() {
            data["voice"] = json!({"name": voice});
            if !speaker.is_empty() { data["voice"]["speaker"] = json!(speaker); }
        }
        link.send("synthesize", data).await?;
        let (mut rate, mut channels, mut pcm) = (22_050u32, 1u16, vec![]);
        loop {
            let event = link.next().await?;
            match event.kind.as_str() {
                "audio-start" | "audio-chunk" => {
                    rate = event.data["rate"].as_u64().map_or(rate, |r| r as u32);
                    channels = event.data["channels"].as_u64().map_or(channels, |c| c as u16);
                    if !(8000..=192_000).contains(&rate) || !(1..=2).contains(&channels) || event.data["width"].as_u64().unwrap_or(2) != 2 {
                        return Err("Piper sent audio Trill can't use".into());
                    }
                    pcm.extend_from_slice(&event.payload);
                    if pcm.len() as u32 / (rate * u32::from(channels) * 2) > super::MAX_SPOKEN_SECS {
                        return Err(format!("That takes more than {} seconds to say. Try a shorter message.", super::MAX_SPOKEN_SECS));
                    }
                }
                "audio-stop" => break,
                _ => {}
            }
        }
        if pcm.is_empty() { return Err("Piper said nothing for that message".to_string()); }
        Ok(super::wav(&pcm, rate, channels))
    };
    // The first use of a voice may download it.
    tokio::time::timeout(Duration::from_secs(90), work).await.map_err(|_| format!("Piper at {address} took too long to answer"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that answers one request with `reply`, and hands back what it was asked.
    async fn server(reply: Vec<u8>) -> (String, tokio::task::JoinHandle<Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        (address, tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let _ = stream.get_mut().write_all(&reply).await;
            serde_json::from_str(&line).unwrap()
        }))
    }

    fn event(kind: &str, data: Value, payload: &[u8]) -> Vec<u8> {
        let data = data.to_string();
        let mut out = format!("{}\n", json!({"type": kind, "data_length": data.len(), "payload_length": payload.len()})).into_bytes();
        out.extend_from_slice(data.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn speaks_with_the_chosen_voice() {
        let format = json!({"rate": 16_000, "width": 2, "channels": 1});
        let reply = [event("audio-start", format.clone(), &[]), event("audio-chunk", format.clone(), &[1, 2, 3, 4]),
            event("audio-chunk", format, &[5, 6]), event("audio-stop", json!({}), &[])].concat();
        let (address, asked) = server(reply).await;
        let wav = speak(&address, "Tea's ready", "en_GB-alba-medium", "2").await.unwrap();
        assert_eq!(&wav[44..], [1, 2, 3, 4, 5, 6]);
        let asked = asked.await.unwrap();
        assert_eq!(asked["type"], "synthesize");
        assert_eq!(asked["data"], json!({"text": "Tea's ready", "voice": {"name": "en_GB-alba-medium", "speaker": "2"}}));
    }

    #[tokio::test]
    async fn lists_voices() {
        let info = json!({"tts": [{"name": "piper", "voices": [
            {"name": "en_US-b", "installed": false, "languages": ["en_US"], "speakers": [{"name": "x"}, {"name": "y"}]},
            {"name": "en_GB-a", "description": "A", "installed": true, "languages": ["en_GB"], "speakers": null},
        ]}]});
        let (address, _asked) = server(event("info", info, &[])).await;
        let found = voices(&address).await.unwrap();
        assert_eq!(found[0].name, "en_GB-a");
        assert!(found[0].installed && found[0].speakers.is_empty());
        assert_eq!(found[1].speakers, ["x", "y"]);
        assert!(!found[1].installed);
    }

    #[tokio::test]
    async fn says_what_went_wrong() {
        // Nothing listening there.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
        assert!(voices(&free).await.unwrap_err().contains("can't reach Piper"));
        let (address, _asked) = server(event("error", json!({"text": "no such voice"}), &[])).await;
        assert_eq!(speak(&address, "x", "", "").await.unwrap_err(), "Piper: no such voice");
        let (address, _asked) = server(b"HTTP/1.1 400 Bad Request\r\n".to_vec()).await;
        assert!(voices(&address).await.unwrap_err().contains("Wyoming"));
        let (address, _asked) = server(b"{\"type\":\"audio-chunk\",\"payload_length\":99999999999}\n".to_vec()).await;
        assert!(speak(&address, "x", "", "").await.is_err());
    }
}
