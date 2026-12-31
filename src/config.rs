//! Configuration: a TOML file plus command-line overrides.
//!
//! The file only needs to hold what someone changed. Everything else takes
//! its built-in default, so a file written years ago keeps working and picks
//! up better defaults automatically. We never rewrite a user's file.
//!
//! `contrib/trill.toml` is the documentation: every setting, commented
//! out at its default. It's written out for new installs and printed by
//! `--print-config`, and tests fail if it and the code disagree.
//!
//! Adding a setting:
//!   1. Add the field to the right section struct with `#[serde(default)]`
//!      semantics (set its value in that struct's `Default`).
//!   2. Document it in `contrib/trill.toml` as `#key = default`, with a
//!      plain-English comment above saying what it does and when to change it.
//!   The tests check both steps happened and that the defaults match.
//!
//! Renaming or moving a setting: add `(old path, new path)` to `MOVED`. Old
//! files keep working and the log says what to change.
//!
//! Changing a default: change it in code and the template. People who never
//! set it get the new value; people who set it keep theirs.
//!
//! Removing a setting: remove it from the struct and the template. Old
//! files that still set it get a harmless "unknown setting, ignored" warning.

use clap::Parser;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::PathBuf;

/// Saving settings into the config file from inside Trill (web UI, setup wizard).
pub mod edit;

#[derive(Parser, Debug)]
#[command(name = "trill", version, after_help = "Use trill medic --help to manage library maintenance on a running server.", about = "Trill, a fast, lean Squeezebox-compatible music server")]
pub struct Args {
    /// Config file (TOML). Created, fully documented, if it doesn't exist.
    #[arg(short, long)]
    pub config: Option<PathBuf>,
    /// Music folder(s). May be given multiple times.
    #[arg(short, long = "music")]
    pub music: Vec<PathBuf>,
    /// Audiobook folder(s), kept separate from music. May be given multiple times.
    #[arg(short = 'b', long = "audiobooks")]
    pub audiobooks: Vec<PathBuf>,
    /// Directory for state, library cache and artwork cache.
    #[arg(short, long)]
    pub data_dir: Option<PathBuf>,
    /// Serve the web UI from this directory for development.
    #[arg(long)]
    pub web_dir: Option<PathBuf>,
    /// HTTP / JSON-RPC / web UI port.
    #[arg(long)]
    pub http_port: Option<u16>,
    /// CLI (telnet) port.
    #[arg(long)]
    pub cli_port: Option<u16>,
    /// SlimProto + discovery port.
    #[arg(long)]
    pub slimproto_port: Option<u16>,
    /// Server name shown to players and apps.
    #[arg(short, long)]
    pub name: Option<String>,
    /// Address to bind to.
    #[arg(long)]
    pub bind: Option<IpAddr>,
    /// Force a full rescan at startup.
    #[arg(long)]
    pub rescan: bool,
    /// Print a documented config file with every setting at its default, then exit.
    #[arg(long)]
    pub print_config: bool,
    /// Show the settings in effect (and where each came from) and any problems
    /// with the config file, then exit.
    #[arg(long)]
    pub check_config: bool,
    /// Run as the streaming daemon (see `[streamer]` in the config).
    #[arg(long)]
    pub streamer: bool,
    /// Print the streamer protocol version this build speaks, then exit.
    #[arg(long)]
    pub streamer_protocol: bool,
    /// Log filter, e.g. "info" or "trill=debug".
    #[arg(long, default_value = "info,lofty=error")]
    pub log: String,
}

/// The documented config file: every setting, commented out at its default.
/// Tests keep it in step with `Config::default()`.
pub const TEMPLATE: &str = include_str!("../contrib/trill.toml");

/// Settings that were renamed or moved: (old path, new path). Old names keep
/// working, with a warning that says what to change.
const MOVED: &[(&str, &str)] = &[
    ("cast.airplay_inputs", "cast.inputs"),
    ("cast.raop_inputs", "cast.inputs"),
    ("cast.ariacast_inputs", "cast.inputs"),
];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// The server's identity for apps and players; set to take over from
    /// another server. Default: generated once and kept in the database.
    pub uuid: Option<String>,
    pub data_dir: PathBuf,
    /// Refuse to start unless media workers can run in the sandbox.
    pub require_media_sandbox: bool,
    pub library: LibraryConfig,
    pub network: NetworkConfig,
    pub lyrics: LyricsConfig,
    pub podcasts: PodcastsConfig,
    pub radio: RadioConfig,
    pub sync: SyncConfig,
    pub players: PlayersConfig,
    pub announce: AnnounceConfig,
    pub cast: CastConfig,
    pub log: LogConfig,
    pub backup: BackupConfig,
    pub remote: crate::remote::RemoteConfig,
    pub assistant: AssistantConfig,
    pub plugins: PluginsConfig,
    pub streamer: StreamerConfig,
    /// Optional web asset directory for a development run.
    #[serde(skip)]
    pub web_dir: Option<PathBuf>,
    /// Where this configuration was read from.
    #[serde(skip)]
    pub source: Option<PathBuf>,
    /// Problems found while reading the file (logged at startup).
    #[serde(skip)]
    pub warnings: Vec<String>,
    /// Settings given on the command line (dotted paths).
    #[serde(skip)]
    pub overridden: Vec<&'static str>,
}

/// The streaming daemon (`trill --streamer`), which keeps players connected
/// and playing while the main server restarts.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct StreamerConfig {
    /// Players connect to the streamer, not to the main server.
    pub enabled: bool,
    /// Where players fetch audio from the streamer.
    pub port: u16,
    /// The main server's link to the streamer. Relative paths are inside the
    /// data directory.
    pub socket: PathBuf,
    /// The streamer's own log. Relative paths are inside the data directory.
    pub log_file: PathBuf,
}

impl Default for StreamerConfig {
    fn default() -> Self {
        StreamerConfig { enabled: false, port: 9001, socket: "streamer.sock".into(), log_file: "streamer.log".into() }
    }
}

impl Config {
    pub fn streamer_socket(&self) -> PathBuf {
        self.data_dir.join(&self.streamer.socket)
    }
    pub fn streamer_log(&self) -> PathBuf {
        self.data_dir.join(&self.streamer.log_file)
    }
}

/// Plugins.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct PluginsConfig {
    /// Space for songs plugins fetch to play (MB); the oldest go first.
    pub track_cache_mb: u64,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        PluginsConfig { track_cache_mb: 2048 }
    }
}

/// The built-in assistant (the Ask panel).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct AssistantConfig {
    /// "claude" (the Claude Code CLI on this machine), "api" or "off".
    pub backend: String,
    pub command: PathBuf,
    /// Empty: the backend's default.
    pub model: String,
    pub api_key_file: Option<PathBuf>,
    pub effort: String,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        AssistantConfig { backend: "claude".into(), command: "claude".into(), model: String::new(), api_key_file: None, effort: "medium".into() }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct LibraryConfig {
    pub music_dirs: Vec<PathBuf>,
    pub audiobook_dirs: Vec<PathBuf>,
    /// Folders of classical music: a library of its own beside Music.
    pub classical_dirs: Vec<PathBuf>,
    pub watch: bool,
    pub intake: bool,
    pub artwork_cache_dir: Option<PathBuf>,
    pub deleted_albums_dir: Option<PathBuf>,
    /// Where new music and audiobooks are dropped to be imported. Default:
    /// `incoming` inside each library folder.
    pub music_inbox: Option<PathBuf>,
    pub audiobook_inbox: Option<PathBuf>,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        LibraryConfig { music_dirs: vec![], audiobook_dirs: vec![], classical_dirs: vec![], watch: true, intake: true, artwork_cache_dir: None, deleted_albums_dir: None, music_inbox: None, audiobook_inbox: None }
    }
}

impl LibraryConfig {
    /// Every library folder and what it holds.
    pub fn roots(&self) -> Vec<(PathBuf, crate::library::Kind)> {
        use crate::library::Kind;
        self.music_dirs.iter().map(|d| (d.clone(), Kind::Music))
            .chain(self.classical_dirs.iter().map(|d| (d.clone(), Kind::Classical)))
            .chain(self.audiobook_dirs.iter().map(|d| (d.clone(), Kind::Audiobook)))
            .collect()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct NetworkConfig {
    pub bind: IpAddr,
    pub http_port: u16,
    pub cli_port: u16,
    pub slimproto_port: u16,
    pub allowed_networks: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
    pub private_media: Vec<std::net::SocketAddr>,
    /// The address given to players and apps (discovery replies come from
    /// it). Default: this computer's main address.
    pub advertise: Option<IpAddr>,
    /// Reverse proxies (e.g. Caddy) whose X-Forwarded-For header is believed.
    pub trusted_proxies: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        NetworkConfig {
            bind: IpAddr::from([0, 0, 0, 0]),
            http_port: 9000,
            cli_port: 9090,
            slimproto_port: 3483,
            allowed_networks: vec!["home".into()],
            allowed_hosts: vec![],
            allowed_origins: vec![],
            private_media: vec![],
            advertise: None,
            trusted_proxies: vec![],
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct LyricsConfig {
    pub fetch: bool,
    pub cache_dir: Option<PathBuf>,
    /// Words and phrases that make a song explicit when its lyrics use them.
    pub explicit_words: Vec<String>,
}

impl Default for LyricsConfig {
    fn default() -> Self {
        LyricsConfig {
            fetch: true,
            cache_dir: None,
            explicit_words: crate::library::explicit::DEFAULT_WORDS.iter().map(|w| w.to_string()).collect(),
        }
    }
}

/// Announcements on players (see `crate::announce`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct AnnounceConfig {
    /// `host:port` of a Piper (Wyoming) server, for typed messages.
    pub piper: String,
    /// Empty: the server's own choice.
    pub voice: String,
    pub speaker: String,
    /// Words a minute, or 0 for as fast as Piper says them.
    pub speed: u32,
}

impl Default for AnnounceConfig {
    fn default() -> Self {
        AnnounceConfig { piper: String::new(), voice: String::new(), speaker: String::new(), speed: 155 }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct PodcastsConfig {
    /// Two-letter country for podcast charts and search.
    pub country: String,
}

impl Default for PodcastsConfig {
    fn default() -> Self {
        // From the system locale (en_GB.UTF-8 -> gb), else the US charts.
        let lang = std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).unwrap_or_default();
        let cc = lang.split(['.', '@']).next().and_then(|l| l.split_once('_')).map(|(_, c)| c.to_lowercase()).filter(|c| c.len() == 2);
        PodcastsConfig { country: cc.unwrap_or_else(|| "us".into()) }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct RadioConfig {
    pub delay_secs: u32,
}

impl Default for RadioConfig {
    fn default() -> Self {
        RadioConfig { delay_secs: 30 }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct SyncConfig {
    pub threshold_ms: u32,
    /// In a group with a Squeezebox, send MP3s to every player decoded and
    /// trimmed here, as FLAC. Players trim MP3s by different rules, so they
    /// would come out of step at each track change.
    pub decode_mp3: bool,
    /// Send those decoded MP3s to Squeezeboxes uncompressed, not as FLAC: a
    /// Radio's FLAC decoder has been seen to drop a few blocks.
    pub squeezebox_pcm: bool,
}

impl Default for SyncConfig {
    fn default() -> Self {
        SyncConfig { threshold_ms: 10, decode_mp3: true, squeezebox_pcm: false }
    }
}

/// Forgetting players that have gone away.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct PlayersConfig {
    /// Forget a player that hasn't connected for this many days; 0 never.
    pub forget_after_days: u32,
    /// The same for players with settings someone chose in Trill: a name,
    /// a usual listener, a group or their own favourites; 0 never. Players
    /// with parental controls are never forgotten automatically.
    pub forget_customised_after_days: u32,
}

impl Default for PlayersConfig {
    fn default() -> Self {
        PlayersConfig { forget_after_days: 30, forget_customised_after_days: 180 }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct CastConfig {
    pub enabled: bool,
    pub airplay_players: bool,
    pub ariacast_players: bool,
    pub inputs: Vec<String>,
}

impl Default for CastConfig {
    fn default() -> Self {
        CastConfig { enabled: true, airplay_players: false, ariacast_players: false, inputs: vec![] }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct LogConfig {
    /// Write the log to this file instead of standard error. Relative paths
    /// are inside the data directory.
    pub file: Option<PathBuf>,
    /// Size at which the file is set aside as `<file>.1` and a new one started.
    pub max_size_mb: u32,
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig { file: None, max_size_mb: 20 }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct BackupConfig {
    /// Daily database backups to keep; 0 turns backups off.
    pub keep: u32,
    pub dir: Option<PathBuf>,
}

impl Default for BackupConfig {
    fn default() -> Self {
        BackupConfig { keep: 7, dir: None }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: crate::PRODUCT_NAME.into(),
            uuid: None,
            data_dir: default_data_dir(),
            require_media_sandbox: false,
            library: LibraryConfig::default(),
            network: NetworkConfig::default(),
            lyrics: LyricsConfig::default(),
            podcasts: PodcastsConfig::default(),
            radio: RadioConfig::default(),
            sync: SyncConfig::default(),
            players: PlayersConfig::default(),
            announce: AnnounceConfig::default(),
            cast: CastConfig::default(),
            log: LogConfig::default(),
            backup: BackupConfig::default(),
            remote: Default::default(),
            assistant: AssistantConfig::default(),
            plugins: PluginsConfig::default(),
            streamer: StreamerConfig::default(),
            web_dir: None,
            source: None,
            warnings: vec![],
            overridden: vec![],
        }
    }
}

pub(crate) fn default_data_dir() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_DATA_HOME") {
        return PathBuf::from(x).join("trill");
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".local/share/trill");
    }
    PathBuf::from("./trill-data")
}

/// The template with every setting uncommented: what a file that sets
/// everything to its documented default looks like.
fn uncommented_template() -> String {
    TEMPLATE
        .lines()
        .map(|l| match l.strip_prefix('#') {
            Some(rest) if rest.starts_with(|c: char| c.is_ascii_lowercase()) => rest,
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Dotted paths of every documented setting, in the template's order,
/// e.g. "network.http_port".
fn known_settings() -> Vec<String> {
    let mut section = String::new();
    let mut out = vec![];
    for line in uncommented_template().lines() {
        let line = line.trim();
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.to_string();
        } else if !line.starts_with('#') && let Some((k, _)) = line.split_once('=') {
            let k = k.trim();
            out.push(if section.is_empty() { k.to_string() } else { format!("{section}.{k}") });
        }
    }
    out
}

fn leaf_paths(t: &toml::Table, prefix: &str) -> Vec<String> {
    let mut out = vec![];
    for (k, v) in t {
        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            toml::Value::Table(sub) => out.extend(leaf_paths(sub, &path)),
            _ => out.push(path),
        }
    }
    out
}

fn get_path<'a>(t: &'a toml::Table, path: &str) -> Option<&'a toml::Value> {
    let mut parts = path.split('.').peekable();
    let mut cur = t;
    while let Some(p) = parts.next() {
        let v = cur.get(p)?;
        if parts.peek().is_none() {
            return Some(v);
        }
        cur = v.as_table()?;
    }
    None
}

fn take_path(t: &mut toml::Table, path: &str) -> Option<toml::Value> {
    match path.split_once('.') {
        None => t.remove(path),
        Some((head, rest)) => {
            let sub = t.get_mut(head)?.as_table_mut()?;
            let v = take_path(sub, rest);
            if sub.is_empty() {
                t.remove(head);
            }
            v
        }
    }
}

fn put_path(t: &mut toml::Table, path: &str, v: toml::Value) {
    match path.split_once('.') {
        None => {
            t.insert(path.to_string(), v);
        }
        Some((head, rest)) => {
            let sub = t.entry(head.to_string()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let Some(sub) = sub.as_table_mut() {
                put_path(sub, rest, v);
            }
        }
    }
}

/// Edit distance, for "did you mean" suggestions.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + (ca != b[j]) as usize).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// Parse a config file's text: renamed settings are moved (with a warning),
/// unknown ones are reported and ignored, anything missing takes its default.
/// Returns the config and the file's own table (after renames).
pub fn parse(text: &str) -> anyhow_lite::Result<(Config, toml::Table)> {
    let mut t: toml::Table = toml::from_str(text)?;
    let mut warnings = vec![];
    // Trill decodes and encodes audio itself now.
    for key in ["ffmpeg", "disable_ffmpeg"] {
        if t.remove(key).is_some() {
            warnings.push(format!("\"{key}\" is ignored: Trill no longer uses FFmpeg. Delete it."));
        }
    }
    if take_path(&mut t, "announce.chime").is_some() {
        warnings.push("\"chime\" in [announce] is ignored: announcements no longer start with a chime. Delete it.".into());
    }
    if let Some(v) = t.remove("require_ffmpeg_sandbox") {
        if t.contains_key("require_media_sandbox") {
            warnings.push("\"require_ffmpeg_sandbox\" has been replaced by \"require_media_sandbox\", which is also set, so it is ignored. Delete it.".into());
        } else {
            warnings.push("\"require_ffmpeg_sandbox\" is now \"require_media_sandbox\". It still works, but please rename it.".into());
            t.insert("require_media_sandbox".into(), v);
        }
    }
    // A destination used to have one opt-in per protocol. Merge by player,
    // preferring the AirPlay 2 name. An explicit empty list opts everyone out.
    if get_path(&t, "cast.inputs").is_none() {
        let mut inputs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &(old, new) in MOVED {
            if new != "cast.inputs" { continue; }
            if let Some(entries) = take_path(&mut t, old) {
                warnings.push(format!("Imported {old}. Manage casting under Settings → Devices."));
                for entry in entries.as_array().ok_or("Expected an array of casting destinations")? {
                    let value = entry.as_str().ok_or("Expected a casting destination")?;
                    if let Some((id, _)) = crate::casting::destination(value) && seen.insert(id) {
                        inputs.push(entry.clone());
                    }
                }
            }
        }
        if !inputs.is_empty() { put_path(&mut t, "cast.inputs", toml::Value::Array(inputs)); }
    }
    for (old, new) in MOVED {
        let is_old = get_path(&t, old).map(|v| !v.is_table()).unwrap_or(false);
        if !is_old {
            continue;
        }
        let v = take_path(&mut t, old).expect("present");
        let (section, key) = new.split_once('.').unwrap_or(("", new));
        if get_path(&t, new).is_some() {
            warnings.push(format!("\"{old}\" has been replaced by \"{key}\" in [{section}], which is also set, so \"{old}\" is ignored. Delete it."));
        } else {
            if *old == key {
                warnings.push(format!("\"{old}\" now belongs in the [{section}] section. It still works where it is, but please move it."));
            } else {
                warnings.push(format!("\"{old}\" is now \"{key}\" in [{section}]. It still works, but please rename it."));
            }
            put_path(&mut t, new, v);
        }
    }
    let known = known_settings();
    for path in leaf_paths(&t, "") {
        if known.contains(&path) {
            continue;
        }
        let hint = known.iter().map(|k| (distance(k, &path), k)).filter(|(d, _)| *d <= 3).min().map(|(_, k)| format!(" Did you mean \"{k}\"?")).unwrap_or_default();
        warnings.push(format!("Unknown setting \"{path}\" is ignored.{hint}"));
    }
    let mut cfg: Config = toml::Value::Table(t.clone()).try_into()?;
    for n in &cfg.network.allowed_networks {
        if !crate::security::valid_network(n) {
            warnings.push(format!("allowed_networks: \"{n}\" isn't a network, so it matches nothing. Use \"home\", an address, or a range like \"10.0.0.0/8\"."));
        }
    }
    cfg.warnings = warnings;
    Ok((cfg, t))
}

impl Config {
    pub fn lyrics_cache(&self) -> PathBuf {
        self.lyrics.cache_dir.clone().unwrap_or_else(|| self.data_dir.join("lyrics"))
    }

    pub fn artwork_cache(&self) -> PathBuf {
        self.library.artwork_cache_dir.clone().unwrap_or_else(|| self.data_dir.join("artwork"))
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.backup.dir.clone().unwrap_or_else(|| self.data_dir.join("backups"))
    }

    pub fn log_file(&self) -> Option<PathBuf> {
        self.log.file.as_ref().map(|f| self.data_dir.join(f))
    }

    pub fn deleted_albums_dir(&self) -> PathBuf {
        self.library.deleted_albums_dir.clone().unwrap_or_else(|| self.data_dir.join("removed-albums"))
    }

    /// Load the config file (writing the documented template if it doesn't
    /// exist yet) and apply command-line overrides. Also returns the file's
    /// own settings, for --check-config.
    pub fn load_with_file(args: &Args) -> anyhow_lite::Result<(Config, toml::Table)> {
        let (mut cfg, file) = match &args.config {
            Some(p) if p.exists() => {
                let text = std::fs::read_to_string(p).map_err(|e| format!("can't read {}: {e}", p.display()))?;
                parse(&text).map_err(|e| format!("{}: {e}", p.display()))?
            }
            Some(p) => {
                let created = p.parent().map(|d| std::fs::create_dir_all(d).is_ok()).unwrap_or(true) && std::fs::write(p, TEMPLATE).is_ok();
                let mut c = Config::default();
                if !created {
                    c.warnings.push(format!("{} doesn't exist and couldn't be created; using built-in defaults.", p.display()));
                }
                (c, toml::Table::new())
            }
            None => (Config::default(), toml::Table::new()),
        };
        cfg.source = args.config.clone();
        cfg.web_dir = args.web_dir.clone();
        if !args.music.is_empty() {
            cfg.library.music_dirs = args.music.clone();
            cfg.overridden.push("library.music_dirs");
        }
        if !args.audiobooks.is_empty() {
            cfg.library.audiobook_dirs = args.audiobooks.clone();
            cfg.overridden.push("library.audiobook_dirs");
        }
        if let Some(d) = &args.data_dir {
            cfg.data_dir = d.clone();
            cfg.overridden.push("data_dir");
        }
        if let Some(p) = args.http_port {
            cfg.network.http_port = p;
            cfg.overridden.push("network.http_port");
        }
        if let Some(p) = args.cli_port {
            cfg.network.cli_port = p;
            cfg.overridden.push("network.cli_port");
        }
        if let Some(p) = args.slimproto_port {
            cfg.network.slimproto_port = p;
            cfg.overridden.push("network.slimproto_port");
        }
        if let Some(n) = &args.name {
            cfg.name = n.clone();
            cfg.overridden.push("name");
        }
        if let Some(b) = args.bind {
            cfg.network.bind = b;
            cfg.overridden.push("network.bind");
        }
        Ok((cfg, file))
    }

    pub fn load(args: &Args) -> anyhow_lite::Result<Config> {
        Self::load_with_file(args).map(|(c, _)| c)
    }

    /// The settings in effect, one per line, each marked with where it came
    /// from, followed by any warnings.
    pub fn report(&self, file: &toml::Table) -> String {
        let mut out = String::new();
        match &self.source {
            Some(p) => out.push_str(&format!("# Settings in effect, from {} and built-in defaults.\n", p.display())),
            None => out.push_str("# Settings in effect. No config file given (--config), so these are built-in defaults.\n"),
        }
        // Show worked-out defaults as the paths actually used.
        let mut resolved = self.clone();
        resolved.library.artwork_cache_dir = Some(self.artwork_cache());
        resolved.library.deleted_albums_dir = Some(self.deleted_albums_dir());
        resolved.lyrics.cache_dir = Some(self.lyrics_cache());
        resolved.backup.dir = Some(self.backup_dir());
        resolved.log.file = self.log_file();
        let eff: toml::Table = toml::Value::try_from(&resolved).ok().and_then(|v| v.as_table().cloned()).unwrap_or_default();
        let mut section = String::new();
        for path in known_settings() {
            let (sec, key) = path.rsplit_once('.').unwrap_or(("", &path));
            if sec != section {
                out.push_str(&format!("\n[{sec}]\n"));
                section = sec.to_string();
            }
            let origin = if self.overridden.contains(&path.as_str()) {
                "command line"
            } else if get_path(file, &path).is_some() {
                "your file"
            } else {
                "default"
            };
            let line = match get_path(&eff, &path) {
                Some(v) => format!("{key} = {v}"),
                None => format!("#{key} = (none)"),
            };
            out.push_str(&format!("{line:<48} # {origin}\n"));
        }
        if self.warnings.is_empty() {
            out.push_str("\n# No problems found.\n");
        } else {
            out.push_str("\n# Problems:\n");
            for w in &self.warnings {
                out.push_str(&format!("#   {w}\n"));
            }
        }
        out
    }
}


/// Tiny error helper so we don't pull in anyhow.
pub mod anyhow_lite {
    pub type Error = Box<dyn std::error::Error + Send + Sync>;
    pub type Result<T> = std::result::Result<T, Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings whose default is worked out at runtime; the template shows an
    /// example value for these instead.
    const COMPUTED: &[&str] = &["name", "uuid", "network.advertise", "data_dir", "library.artwork_cache_dir", "library.deleted_albums_dir", "library.music_inbox", "library.audiobook_inbox", "lyrics.cache_dir", "podcasts.country", "log.file", "backup.dir", "remote.relay", "remote.private_relay", "remote.server", "remote.token", "assistant.api_key_file"];

    #[test]
    fn template_documents_every_setting() {
        let mut d = Config::default();
        d.library.artwork_cache_dir = Some("/x".into());
        d.library.deleted_albums_dir = Some("/x".into());
        d.library.music_inbox = Some("/x".into());
        d.library.audiobook_inbox = Some("/x".into());
        d.lyrics.cache_dir = Some("/x".into());
        d.uuid = Some("x".into());
        d.network.advertise = Some(IpAddr::from([10, 0, 0, 1]));
        d.log.file = Some("/x".into());
        d.backup.dir = Some("/x".into());
        d.remote.relay = Some("x".into());
        d.remote.private_relay = Some("x".into());
        d.assistant.api_key_file = Some("/x".into());
        let all = leaf_paths(toml::Value::try_from(&d).unwrap().as_table().unwrap(), "");
        let known = known_settings();
        for p in &all {
            assert!(known.contains(p), "setting \"{p}\" is missing from contrib/trill.toml");
        }
        for p in &known {
            assert!(all.contains(p), "contrib/trill.toml documents \"{p}\", which isn't a setting");
        }
    }

    #[test]
    fn template_defaults_match_code() {
        let (mut t, _) = parse(&uncommented_template()).unwrap();
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
        let d = Config::default();
        // Computed defaults: the template shows examples.
        t.name = d.name.clone();
        t.data_dir = d.data_dir.clone();
        t.library.artwork_cache_dir = None;
        t.library.deleted_albums_dir = None;
        t.library.music_inbox = None;
        t.library.audiobook_inbox = None;
        t.lyrics.cache_dir = None;
        t.podcasts.country = d.podcasts.country.clone();
        t.uuid = None;
        t.network.advertise = None;
        t.log.file = None;
        t.backup.dir = None;
        t.remote = d.remote.clone();
        t.assistant.api_key_file = None;
        assert_eq!(t, d, "a default in contrib/trill.toml differs from the code");
        for c in COMPUTED {
            assert!(known_settings().iter().any(|k| k == c));
        }
    }

    #[test]
    fn template_as_is_is_all_defaults() {
        let (c, file) = parse(TEMPLATE).unwrap();
        assert!(c.warnings.is_empty());
        assert!(leaf_paths(&file, "").is_empty());
        assert_eq!(c, Config::default());
    }

    #[test]
    fn unknown_settings_are_reported() {
        let (c, _) = parse("[network]\nallowed_host = [\"x\"]\n[lyrcs]\nfetch = false\n").unwrap();
        assert!(c.lyrics.fetch);
        assert_eq!(c.warnings.len(), 2, "{:?}", c.warnings);
        assert!(c.warnings.iter().any(|w| w.contains("Did you mean \"network.allowed_hosts\"")));
        assert!(c.warnings.iter().any(|w| w.contains("Did you mean \"lyrics.fetch\"")));
    }

    #[test]
    fn bad_values_are_errors() {
        assert!(parse("[network]\nhttp_port = \"nine thousand\"\n").is_err());
    }
}
