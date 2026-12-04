#[cfg(all(target_os = "linux", feature = "alsa"))]
mod alsa;
#[cfg(all(target_os = "linux", feature = "pulse"))]
mod pulse;

use std::env;
use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use trill_slimproto_player::{Config, Format, Output};

const USAGE: &str = "Usage: slimproto-player SERVER[:PORT] [-m MAC] [-n NAME] [--pulse [SINK] | --alsa DEVICE | --clock]";
const SLIMPROTO_PORT: u16 = 3483;

#[derive(Default)]
enum OutputMode {
    #[default]
    Desktop,
    #[cfg(all(target_os = "linux", feature = "pulse"))]
    Pulse(Option<String>),
    #[cfg(all(target_os = "linux", feature = "alsa"))]
    Alsa(String),
    Clock,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!(
            "{USAGE}\n\n  -s, --server SERVER   IP address or hostname (default port {SLIMPROTO_PORT})\n  -m, --mac MAC        Player identity (defaults to a network interface MAC)\n  -n, --name NAME      Player name (defaults to the system hostname)"
        );
        return Ok(());
    }
    let mut arguments = args.iter().map(String::as_str).peekable();
    let mut positional = Vec::new();
    let mut server = None;
    let mut mac = None;
    let mut name = None;
    let mut output = None;
    while let Some(argument) = arguments.next() {
        let field = match argument {
            "-s" | "--server" => &mut server,
            "-m" | "--mac" => &mut mac,
            "-n" | "--name" => &mut name,
            _ => {
                let mode = match argument {
                    "--clock" => OutputMode::Clock,
                    #[cfg(all(target_os = "linux", feature = "pulse"))]
                    "--pulse" => {
                        let sink = arguments
                            .next_if(|value| !value.starts_with('-'))
                            .map(str::to_owned);
                        OutputMode::Pulse(sink)
                    }
                    #[cfg(all(target_os = "linux", feature = "alsa"))]
                    "--alsa" => {
                        OutputMode::Alsa(option_value(&mut arguments, argument)?.to_owned())
                    }
                    _ if argument.starts_with('-') => {
                        return Err(invalid_argument(format!("Unknown option: {argument}")));
                    }
                    _ => {
                        positional.push(argument);
                        continue;
                    }
                };
                if output.replace(mode).is_some() {
                    return Err(invalid_argument("Choose one audio output"));
                }
                continue;
            }
        };
        if field
            .replace(option_value(&mut arguments, argument)?)
            .is_some()
        {
            return Err(invalid_argument(format!("Repeated option: {argument}")));
        }
    }

    let positional = positional.as_slice();
    let (server, legacy) = match (server, positional) {
        (Some(server), []) => (server, &[][..]),
        (None, [server, legacy @ ..]) => (*server, legacy),
        _ => return Err(invalid_argument(USAGE)),
    };
    let (mac, name) = match legacy {
        [] => (mac, name),
        [old_mac] if mac.is_none() => (Some(*old_mac), name),
        [old_mac, old_name] if mac.is_none() && name.is_none() => (Some(*old_mac), Some(*old_name)),
        _ => return Err(invalid_argument(USAGE)),
    };
    let config = Config {
        server: resolve_server(server)?,
        address: mac.map_or_else(default_mac, parse_mac)?,
        name: name.map_or_else(default_name, str::to_owned),
        local_volume: false,
    };
    let stop = AtomicBool::new(false);
    match output.unwrap_or_default() {
        OutputMode::Clock => trill_slimproto_player::play(&config, &mut ClockOutput::new(), &stop),
        #[cfg(all(target_os = "linux", feature = "alsa"))]
        OutputMode::Alsa(device) => {
            trill_slimproto_player::play(&config, &mut alsa::Device::new(&device)?, &stop)
        }
        #[cfg(all(target_os = "linux", feature = "pulse"))]
        OutputMode::Desktop | OutputMode::Pulse(None) => trill_slimproto_player::play(
            &config,
            &mut pulse::Device::new(None, &config.name)?,
            &stop,
        ),
        #[cfg(all(target_os = "linux", feature = "pulse"))]
        OutputMode::Pulse(Some(sink)) => trill_slimproto_player::play(
            &config,
            &mut pulse::Device::new(Some(&sink), &config.name)?,
            &stop,
        ),
        #[cfg(not(all(target_os = "linux", feature = "pulse")))]
        OutputMode::Desktop => Err(invalid_argument(
            "Choose an audio output. This build omits PulseAudio.",
        )),
    }
}

fn invalid_argument(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn option_value<'a>(
    args: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    option: &str,
) -> io::Result<&'a str> {
    args.next_if(|value| !value.starts_with('-'))
        .ok_or_else(|| invalid_argument(format!("{option} needs a value")))
}

fn parse_mac(mac: &str) -> io::Result<[u8; 6]> {
    let octets = mac
        .split(':')
        .map(|s| u8::from_str_radix(s, 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid_argument("MAC must have six hexadecimal octets"))?;
    let address: [u8; 6] = octets
        .try_into()
        .map_err(|_| invalid_argument("MAC must have six hexadecimal octets"))?;
    if address == [0; 6] || address[0] & 1 != 0 {
        return Err(invalid_argument("Use a unique unicast MAC"));
    }
    Ok(address)
}

fn default_mac() -> io::Result<[u8; 6]> {
    let interfaces = fs::read_dir("/sys/class/net").into_iter().flatten();
    interfaces
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let address = parse_mac(fs::read_to_string(path.join("address")).ok()?.trim()).ok()?;
            // Prefer physical interfaces and permanent addresses. Interface
            // order breaks ties without following changes to the network route.
            let virtual_device = !path.join("device").exists();
            let permanent = fs::read_to_string(path.join("addr_assign_type"))
                .is_ok_and(|kind| kind.trim() == "0");
            let index = fs::read_to_string(path.join("ifindex"))
                .ok()?
                .trim()
                .parse::<u32>()
                .ok()?;
            Some(((virtual_device, !permanent, index), address))
        })
        .min_by_key(|&(priority, _)| priority)
        .map(|(_, address)| address)
        .ok_or_else(|| io::Error::other("No usable network MAC found. Set one with -m MAC."))
}

fn default_name() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|hostname| hostname.trim().to_owned())
        .filter(|hostname| {
            !hostname.is_empty() && hostname.len() <= 63 && !hostname.chars().any(char::is_control)
        })
        .unwrap_or_else(|| "Trill Player".to_owned())
}

fn resolve_server(server: &str) -> io::Result<SocketAddr> {
    if let Ok(address) = server.parse::<SocketAddr>() {
        return Ok(address);
    }
    if let Ok(ip) = server.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, SLIMPROTO_PORT));
    }
    // Trill's SlimProto media address is IPv4 when explicitly supplied.
    let mut addresses = if server.contains(':') {
        server.to_socket_addrs()
    } else {
        (server, SLIMPROTO_PORT).to_socket_addrs()
    }
    .map_err(|error| io::Error::new(error.kind(), format!("Cannot resolve {server}: {error}")))?;
    let first = addresses.next();
    first
        .filter(SocketAddr::is_ipv4)
        .or_else(|| addresses.find(SocketAddr::is_ipv4))
        .or(first)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("No address for {server}")))
}

struct ClockOutput {
    rate: u32,
    channels: usize,
    deadline: Instant,
}

impl ClockOutput {
    fn new() -> Self {
        Self {
            rate: 1,
            channels: 1,
            deadline: Instant::now(),
        }
    }
}

impl Output for ClockOutput {
    fn configure(&mut self, format: Format) -> io::Result<()> {
        self.rate = format.rate;
        self.channels = usize::from(format.channels);
        self.clear()
    }

    fn write(&mut self, samples: &[i32]) -> io::Result<usize> {
        let frames = samples.len() / self.channels;
        self.deadline = self.deadline.max(Instant::now())
            + Duration::from_secs_f64(frames as f64 / f64::from(self.rate));
        Ok(frames)
    }

    fn queued_frames(&mut self) -> io::Result<usize> {
        let duration = self.deadline.saturating_duration_since(Instant::now());
        Ok((duration.as_nanos() * u128::from(self.rate)).div_ceil(1_000_000_000) as usize)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.deadline = Instant::now();
        Ok(())
    }
}
