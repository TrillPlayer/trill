use super::*;
use shairplay::{
    AirPlayMode, AudioFormat, AudioHandler, AudioSession, BindConfig, MdnsScope, RaopServer, TrackMetadata,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

struct Handler {
    target: Target,
    allowed: AtomicBool,
    volume: Arc<AtomicU32>,
    title: watch::Sender<String>,
}
struct Session {
    input: Option<mpsc::Sender<Bytes>>,
    volume: Arc<AtomicU32>,
}

impl AudioHandler for Handler {
    fn on_client_connected(&self, addr: &str) {
        self.allowed.store(addr.parse().is_ok_and(|ip| local(ip) && self.target.server.ip_allowed(ip)), Relaxed);
        self.title.send_replace(String::new());
        self.volume.store(1f32.to_bits(), Relaxed);
    }
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        let allowed = self.allowed.load(Relaxed) && format.channels == 2 && format.sample_rate == RATE;
        Box::new(Session {
            input: allowed.then(|| self.target.input("AirPlay", RATE, self.title.subscribe())),
            volume: self.volume.clone(),
        })
    }
    fn on_volume(&self, db: f32) {
        let gain = if db <= -144. { 0. } else { 10f32.powf(db.min(0.) / 20.) };
        self.volume.store(gain.to_bits(), Relaxed);
    }
    fn on_metadata(&self, m: &TrackMetadata) {
        self.title.send_replace(label(m.title.as_deref(), m.artist.as_deref()));
    }
}
impl AudioSession for Session {
    fn audio_process(&mut self, samples: &[f32]) {
        if let Some(tx) = &self.input
            && !tx.is_closed()
            && !samples.is_empty()
        {
            let _ = tx.try_send(pcm(samples, f32::from_bits(self.volume.load(Relaxed))));
        }
    }
}

pub(super) fn receiver(target: Target, port: u16) -> Result<RaopServer> {
    let bind = BindConfig::new().addrs([target.server.cfg.network.bind]).port(port);
    let builder = RaopServer::builder()
        .name(&target.name)
        .hwaddr(target.hw)
        .mdns_scope(if target.server.cfg.network.bind.is_unspecified() {
            MdnsScope::All
        } else {
            MdnsScope::from_bind(&bind)
        })
        .bind(bind)
        .mode(AirPlayMode::AirPlay2)
        .max_clients(1)
        .output_sample_rate(RATE)
        .output_max_channels(2);
    Ok(builder.build(Arc::new(Handler {
        target,
        allowed: AtomicBool::new(false),
        volume: Arc::new(AtomicU32::new(1f32.to_bits())),
        title: watch::channel(String::new()).0,
    }))?)
}
pub(super) async fn receive(target: Target, port: u16, mut stop: watch::Receiver<bool>) -> Result<()> {
    let mut server = receiver(target, port)?;
    server.start().await?;
    let info = server.service_info();
    tracing::info!("AirPlay {} listening on {}", info.airplay_name, info.port);
    let _ = stop.changed().await;
    server.stop().await;
    Ok(())
}
