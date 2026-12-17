//! AirPlay uses a blocking control channel on a dedicated worker. Only a few
//! packets are queued so stop/seek cannot leave a decoder running ahead.
use super::*;
use cidermill_airplay::{
    ControlChannel, NtpTimestamp, OsRng, RtpTimestamp,
    audio::{
        self, AudioSendConfig, AudioSendState, RealtimeAction, RealtimeSender, StreamFormat, StreamType, TimingMode,
        rtp,
    },
    raop,
};
use std::{collections::VecDeque, net::UdpSocket, sync::atomic::Ordering::Relaxed, thread::sleep, time::Instant};

struct Stream {
    rx: mpsc::Receiver<Bytes>,
    play: Arc<output::Playback>,
    data: UdpSocket,
    control: UdpSocket,
    peer: IpAddr,
}
impl Stream {
    fn next(&mut self) -> Option<Vec<i32>> {
        if self.rx.is_closed() && self.rx.is_empty() {
            return None;
        }
        if self.play.paused.load(Relaxed) {
            if self.rx.is_closed() {
                return None;
            }
            return Some(vec![0; 704]);
        }
        let bytes = self.rx.blocking_recv()?;
        if bytes.is_empty() {
            return Some(vec![0; 704]); // drain without advancing the track clock
        }
        let gain = self.play.gain.load(Relaxed) as i64;
        self.play.advance(bytes.len() / 4);
        Some(bytes.chunks_exact(2).map(|x| ((i16::from_le_bytes([x[0], x[1]]) as i64 * gain) >> 16) as i32).collect())
    }

    fn classic(mut self, mut channel: ControlChannel, encrypted: bool) -> Result<()> {
        let timing = cidermill_airplay::timing::TimingServer::start()?;
        let mut cfg = raop::RaopSenderConfig::new(
            channel.connection(),
            self.peer,
            audio::AlacConfig::new(352, 16, 2, RATE)?,
            self.control.local_addr()?.port(),
            timing.port(),
        );
        if encrypted {
            cfg = cfg.encrypted(raop::rsa::RsaPublicKey::airport_express());
        }
        let mut sender = raop::RaopSender::new(cfg, &mut OsRng)?;
        let mut stamp = fastrand::u32(..);
        loop {
            match sender.poll() {
                raop::Action::Send { request, .. } => sender.on_result(channel.request(request))?,
                raop::Action::ConnectData { server_port, control_port, .. } => {
                    self.data.connect((self.peer, server_port))?;
                    self.control.connect((self.peer, control_port))?;
                    sender.data_connected(RtpTimestamp::new(stamp));
                }
                raop::Action::StartStreaming { .. } => {
                    let mut packets = sender.packetizer()?;
                    let mut history = VecDeque::with_capacity(256);
                    let mut due = Instant::now();
                    let mut buf = [0; 64];
                    while let Some(samples) = self.next() {
                        sleep(due.saturating_duration_since(Instant::now()));
                        let now = RtpTimestamp::new(stamp);
                        if packets.packets() % 125 == 0 {
                            let sync = rtp::SyncPacket::new(
                                packets.packets() == 0,
                                RtpTimestamp::new(stamp.wrapping_sub(88200)),
                                NtpTimestamp::now(),
                                now,
                            );
                            let _ = self.control.send(&sync.encode());
                        }
                        let packet = packets.packetize(now, &samples)?;
                        self.data.send(&packet.bytes)?;
                        if history.len() == 256 {
                            history.pop_front();
                        }
                        history.push_back(packet);
                        if let Ok(n) = self.control.recv(&mut buf)
                            && let Ok(req) = rtp::RetransmitRequest::parse(&buf[..n])
                        {
                            for seq in req.lost_sequences().take(32) {
                                if let Some(old) = history.iter().find(|p| p.sequence == seq) {
                                    let _ = self.control.send(&rtp::retransmit_reply(seq, &old.bytes));
                                }
                            }
                        }
                        stamp = stamp.wrapping_add(352);
                        due = due.max(Instant::now() - Duration::from_millis(40))
                            + Duration::from_secs_f64(352. / 44100.);
                    }
                    sender.stop();
                }
                raop::Action::Finished => return Ok(()),
                raop::Action::Failed(e) => return Err(e.into()),
                _ => return Err("AirPlay setup stalled".into()),
            }
        }
    }

    fn modern(mut self, mut channel: ControlChannel) -> Result<()> {
        use cidermill_airplay::{Auth, pairing::TransientStyle};
        channel.authenticate(Auth::Transient(TransientStyle::Ios26), &mut OsRng)?;
        let _session = channel.start_media_session()?;
        let config = AudioSendConfig::generate(
            channel.connection(),
            StreamType::Realtime,
            StreamFormat::ALAC_44100_16_STEREO,
            self.control.local_addr()?.port(),
            TimingMode::Ntp,
            &mut OsRng,
        );
        let mut state = AudioSendState::new(config);
        let clock = Instant::now();
        let mut active = None::<RealtimeSender>;
        let mut buf = [0; 2048];
        loop {
            let now = clock.elapsed();
            match state.poll(now) {
                audio::Action::Send { request, .. } => state.on_response(&channel.session_request(request)?)?,
                audio::Action::ConnectData { data_port, .. } => {
                    self.data.connect((self.peer, data_port))?;
                    state.data_connected();
                }
                audio::Action::StartStreaming { .. } => {
                    active = Some(RealtimeSender::from_state(&state, self.peer, now)?.with_latency_frames(0))
                }
                audio::Action::Failed { reason, .. } => return Err(reason.into()),
                audio::Action::Finished => return Ok(()),
                _ => {
                    let Some(sender) = active.as_mut() else {
                        sleep(Duration::from_millis(5));
                        continue;
                    };
                    if let Ok((n, from)) = self.control.recv_from(&mut buf)
                        && from.ip() == self.peer
                    {
                        sender.receive_control(&buf[..n], from);
                    }
                    match sender.next_action(now, NtpTimestamp::now()) {
                        RealtimeAction::Send(t) => {
                            let _ = self.control.send_to(t.data, t.to);
                        }
                        RealtimeAction::Wait(until) => sleep(until.saturating_sub(now).min(Duration::from_millis(10))),
                        RealtimeAction::Audio => {
                            let Some(samples) = self.next() else {
                                state.stop();
                                active = None;
                                continue;
                            };
                            sender.skip_to_backlog(sender.next_packet_due(), now);
                            self.data.send(sender.packet(&samples)?)?;
                        }
                    }
                }
            }
        }
    }
}
pub(super) fn play(dev: output::Device, rx: mpsc::Receiver<Bytes>, play: Arc<output::Playback>) -> Result<()> {
    let peer = dev.addr.ip();
    let channel =
        ControlChannel::builder(peer.to_string()).port(dev.addr.port()).timeout(Duration::from_secs(5)).connect()?;
    let local = channel.connection().local_ip();
    let stream = Stream { rx, play, peer, data: UdpSocket::bind((local, 0))?, control: UdpSocket::bind((local, 0))? };
    stream.control.set_nonblocking(true)?;
    if dev.kind == RAOP { stream.classic(channel, dev.encrypted) } else { stream.modern(channel) }
}
