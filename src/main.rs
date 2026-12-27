//! Trill: a fast, lean Squeezebox-compatible music server.

#[cfg(all(test, trill_fuzz))]
#[path = "../fuzz/driver.rs"]
mod fuzz_driver;
#[cfg(all(test, trill_fuzz))]
#[path = "../fuzz/server.rs"]
mod fuzz_server;
#[cfg(all(test, trill_fuzz))]
use fuzz_server::exercise;

mod access;
mod applets;
mod artfetch;
mod audio;
pub use artfetch::norm as artfetch_norm;
mod activity;
mod audit;
mod backup;
mod board;
mod cast;
mod casting;
mod webplayer;
mod plugins;
mod outbound;
mod classical;
mod cli;
mod cometd;
mod commands;
mod config;
mod core;
mod fields;
mod genres;
mod http;
mod agents;
mod announce;
mod assistant;
mod medic;
mod media_worker;
mod intake;
mod jive;
mod library;
mod logfile;
mod lyrion;
mod parental;
mod podcasts;
mod prefs;
mod radio;
mod queue;
mod remote;
mod restart;
mod scrobble;
mod security;
mod server;
mod shared;
mod shutdown;
mod adaptive;
mod similar;
mod slimproto;
mod state;
mod toplists;
mod tours;
mod users;
mod stream;
mod streamer;
mod watch;

/// glibc allocator tuning: few arenas, and a way to hand freed memory back
/// to the OS after bursts (scans, artwork resizing).
pub mod mem {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }
    pub fn init() {
        #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
        unsafe {
            mallopt(-8 /* M_ARENA_MAX */, 2);
            // Fixed (not dynamic) mmap threshold: big transient buffers such as
            // decoded cover art go straight back to the OS when freed instead
            // of fragmenting the heap.
            mallopt(-3 /* M_MMAP_THRESHOLD */, 256 * 1024);
        }
    }
    pub fn trim() {
        #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
        unsafe {
            malloc_trim(0);
        }
    }
}

use clap::Parser;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Version reported to players and apps (they gate features on LMS versions).
pub const LMS_VERSION: &str = "8.5.2";
pub const PRODUCT_NAME: &str = "Trill";
pub const USER_AGENT: &str = concat!("Trill/", env!("CARGO_PKG_VERSION"), " (https://github.com/TrillPlayer/trill)");

/// rustls with *ring*, which keeps the build free of aws-lc's C toolchain.
/// rustls deprecates it because it has no post-quantum key exchange.
#[allow(deprecated)]
pub fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// A reqwest client builder, with the TLS provider it needs installed first.
pub fn http_client() -> reqwest::ClientBuilder {
    static TLS: std::sync::Once = std::sync::Once::new();
    TLS.call_once(|| {
        let _ = ring_provider().install_default();
    });
    reqwest::Client::builder()
}

fn main() {
    let mode = std::env::args_os().nth(1);
    if mode.as_deref().and_then(|v|v.to_str())==Some("medic") {
        if let Err(e)=medic::terminal::cli(){eprintln!("Medic: {e}");std::process::exit(1);}
        return;
    }
    if mode.as_deref().and_then(|v|v.to_str())==Some("--medic-infer") {
        if let Err(e)=medic::models::infer() {eprintln!("{e}");std::process::exit(1);}
        return;
    }
    if mode.as_deref().and_then(|v| v.to_str()) == Some("--audio-job") {
        if let Err(e) = audio::job::worker(std::env::args_os().skip(2).collect()) {
            eprintln!("audio worker: {e}");
            std::process::exit(1);
        }
        return;
    }
    mem::init();
    // SQLite keeps memory statistics (which Trill never reads) under one
    // global lock taken on every allocation: with it, four searches at
    // once took as long as four in a row. Must come before the first
    // connection opens.
    unsafe {
        rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_MEMSTATUS, 0i32);
    }
    let args = config::Args::parse();
    if args.print_config {
        print!("{}", config::TEMPLATE);
        return;
    }
    if args.streamer_protocol {
        println!("{}", streamer::PROTOCOL);
        return;
    }
    if args.check_config {
        match config::Config::load_with_file(&args) {
            Ok((c, file)) => {
                print!("{}", c.report(&file));
                std::process::exit(if c.warnings.is_empty() { 0 } else { 2 });
            }
            Err(e) => {
                eprintln!("config error: {e}");
                std::process::exit(1);
            }
        }
    }
    let cfg = match config::Config::load(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config error: {e}");
            std::process::exit(1);
        }
    };
    // Create the private store before opening logs, SQLite, or plugin caches.
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Err(e) = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&cfg.data_dir) {
            eprintln!("cannot create Trill data directory: {e}");
            std::process::exit(1);
        }
    }
    if args.streamer {
        streamer::daemon::main(cfg, &args.log);
    }
    crate::outbound::configure(&cfg.network.private_media);
    let filter = tracing_subscriber::EnvFilter::try_new(&args.log).unwrap_or_else(|_| "info".into());
    let log = tracing_subscriber::fmt().with_env_filter(filter).with_target(false);
    match cfg.log_file() {
        Some(path) => match logfile::LogFile::open(&path, u64::from(cfg.log.max_size_mb) * 1024 * 1024) {
            Ok(file) => log.with_ansi(false).with_writer(move || file.clone()).init(),
            Err(e) => {
                eprintln!("can't open log file {}: {e}", path.display());
                std::process::exit(1);
            }
        },
        None => log.init(),
    }
    for w in &cfg.warnings {
        tracing::warn!("config: {w}");
    }
    if let Err(e) = media_worker::pin_exe(&cfg.data_dir.join("worker")) {
        tracing::warn!("couldn't keep a copy of the server for media workers: {e}");
    }
    if let Err(e) = media_worker::configure_workers(cfg.require_media_sandbox)
    {
        tracing::error!("{e}");
        std::process::exit(1);
    }
    // A small runtime is plenty; the heavy lifting (scan, decode) uses blocking threads.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(32)
        .thread_stack_size(512 * 1024)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async_main(cfg, args.rescan));
    // Don't wait for long blocking work (a library check, a scan) to finish
    // before exiting: a restart waited a minute on one, with nothing
    // playing. State is saved by now; a few seconds let short writes end.
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
}

async fn async_main(cfg: config::Config, force_rescan: bool) {
    tracing::info!("{PRODUCT_NAME} {} starting as \"{}\"; music: {:?}; data: {}", env!("CARGO_PKG_VERSION"), cfg.name, cfg.library.music_dirs, cfg.data_dir.display());
    library::explicit::configure(&cfg.lyrics.explicit_words);
    intake::configure(&cfg.library);
    let (server, core_rx) = server::Server::new(cfg);
    // Downloaded lyrics live in their own database; data providers supply them.
    if let Err(error) = library::lyrics::open_store(&server.cfg.data_dir.join("lyrics.db"), &server.lib.db) {
        tracing::error!("couldn't open the lyrics database: {error}");
    }
    library::lyrics::set_storage_database(server.plugins.data_settings().lyrics_storage == "database");
    plugins::install(&server);
    if let Err(error) = toplists::open(&server.cfg.data_dir.join("metadata.db"), &server.lib.db) {
        tracing::error!("couldn't open the metadata database: {error}");
    }
    tokio::spawn(scrobble::run(server.lib.clone()));
    tokio::spawn(server.clone().run_lyrics_prep());
    // Songs found to be explicit leave age-restricted queues at once.
    {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<library::TrackId>>();
        library::explicit::on_newly_explicit(tx);
        let s = server.clone();
        tokio::spawn(async move {
            while let Some(ids) = rx.recv().await {
                s.call(move |c| c.pull_from_restricted(&ids)).await;
            }
        });
    }
    // Check every song's lyrics for explicit words when the list has changed.
    {
        let s = server.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(n) = s.lib.explicit_pass(&s.cfg.lyrics.explicit_words) {
                tracing::info!("checked lyrics for explicit words: {n} song(s) changed");
            }
        });
    }
    tokio::spawn(core::run(server.clone(), core_rx));
    tokio::spawn(cometd::run(server.clone()));
    // Artists' other names, from their artist.nfo files.
    {
        let lib = server.lib.clone();
        tokio::task::spawn_blocking(move || library::aliases::load_from_nfos(&lib));
    }
    // Which albums lack covers, worked out in the background for Settings.
    {
        let lib = server.lib.clone();
        tokio::task::spawn_blocking(move || {
            let n = artfetch::missing(&lib).len();
            tracing::info!("{n} album(s) without artwork");
        });
    }

    // HTTP navigation can request tours as soon as the listener opens.
    tours::start(server.clone());
    // A player may reconnect immediately, before the startup scan finishes.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    let spawn_net = |name: &'static str, fut: std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>>| {
        tokio::spawn(async move {
            if let Err(e) = fut.await {
                tracing::error!("{name} failed: {e}");
                std::process::exit(2);
            }
        });
    };
    if server.cfg.streamer.enabled {
        // The streamer holds the player port; players reach the core through it.
        streamer::link::start(server.clone());
    } else {
        spawn_net("slimproto", Box::pin(slimproto::run_tcp(server.clone(), server.cfg.network.slimproto_port)));
    }
    spawn_net("discovery", Box::pin(slimproto::run_discovery(server.clone(), server.cfg.network.slimproto_port)));
    spawn_net("http", Box::pin(http::run(server.clone())));
    spawn_net("cli", Box::pin(cli::run(server.clone())));
    tokio::spawn(remote::run(server.clone()));

    // Incremental scan at startup is cheap (only changed files are read).
    // When the rules for splitting artist credits change, re-read everything once.
    let rules_changed = server.lib.db.get_setting("credit_rules").as_deref() != Some(library::scan::CREDIT_RULES);
    if rules_changed {
        tracing::info!("artist credit rules changed: re-reading the whole library once");
        server.lib.db.set_setting("credit_rules", Some(library::scan::CREDIT_RULES));
    }
    if server.lib.db.get_setting("date_rules").as_deref() != Some(library::scan::DATE_RULES) {
        match server.lib.db.write(|db| db.execute("UPDATE tracks SET mtime = -1 WHERE kind = 0 AND year = 0", [])) {
            Ok(tracks) => {
                tracing::info!("date tag rules changed: re-reading {tracks} music tracks with no indexed year");
                server.lib.db.set_setting("date_rules", Some(library::scan::DATE_RULES));
            }
            Err(e) => tracing::warn!("could not queue undated tracks for a tag refresh: {e}"),
        }
    }
    server.rescan(force_rescan || rules_changed);
    if server.cfg.library.intake {
        intake::start(server.clone());
    }
    library::tagqueue::start(server.clone());
    genres::resume(server.lib.clone());
    tokio::spawn(toplists::ahead::run(server.lib.clone()));
    medic::start(server.clone());
    medic::jobs::start(server.clone());
    if let Err(e)=medic::terminal::listen(server.clone()){tracing::warn!("Medic CLI unavailable: {e}");}
    assistant::start(server.clone());
    casting::start(server.clone());
    if server.cfg.cast.enabled {
        cast::start(server.clone());
    }
    if server.cfg.library.watch {
        watch::start(server.clone());
    }
    backup::start(server.clone());
    http::songboards::start(server.clone());

    let restarting = tokio::select! {
        _ = tokio::signal::ctrl_c() => false,
        _ = term.recv() => false,
        _ = restart::NOW.notified() => true,
    };
    tracing::info!("shutting down");
    server.call(|c| c.note_resume()).await; // where players are, to carry on after the restart
    server.call(|c| c.note_for_streamer()).await; // the streamer's copy, to carry on without stopping
    streamer::link::flush().await;
    server.call(|_| ()).await; // let the core flush pending prefs
    server.mark_dirty();
    server.save_state_if_dirty();
    if restarting {
        restart::exec_self();
    }
    shutdown::stop().await;
}
