//! One launch policy for media workers, including the synchronous PCM fallback.
//! Select it once, before accepting requests. Never retry a failed job outside
//! its sandbox. Network jobs still need a host egress policy for nested URLs.
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const LAME: &str = "/usr/bin/lame";
const BWRAP: &str = "/usr/bin/bwrap";
const PRLIMIT: &str = "/usr/bin/prlimit";
static SANDBOX: OnceLock<bool> = OnceLock::new();

#[cfg(test)]
pub fn configure(bin: &Path, required: bool) -> io::Result<()> {
    configure_workers(Some(bin), required)
}

pub fn configure_workers(ffmpeg: Option<&Path>, required: bool) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let available = cfg!(target_os = "linux")
        && Path::new(BWRAP).is_file()
        && Path::new(PRLIMIT).is_file()
        && match ffmpeg {
            Some(bin) => build(bin, false, &[], true)?.arg("-version").status(),
            None => worker(&exe, false, &[], true)?.arg("--version").status(),
        }.is_ok_and(|status| status.success());
    if !available && required {
        return Err(io::Error::other(
            "Media sandbox required but unavailable. Check bwrap, prlimit and user namespaces",
        ));
    }
    if available {
        tracing::info!("Media sandbox active (FFmpeg enabled: {})", ffmpeg.is_some());
    } else {
        tracing::warn!(
            "Media sandbox unavailable. Media workers will run with the server account's access"
        );
    }
    SANDBOX
        .set(available)
        .map_err(|_| io::Error::other("media workers already configured"))
}

fn sandboxed() -> bool {
    *SANDBOX
        .get()
        .expect("configure media workers before playback")
}

pub struct Binding<'a> {
    pub file: &'a Path,
    pub target: &'static str,
    pub writable: bool,
}

impl Binding<'_> {
    pub fn path(&self) -> &Path {
        if sandboxed() {
            Path::new(self.target)
        } else {
            self.file
        }
    }
}

fn worker(bin: &Path, network: bool, files: &[Binding<'_>], isolate: bool) -> io::Result<Command> {
    let mut cmd = if isolate {
        let mut c = Command::new(PRLIMIT);
        c.args([
            "--as=1073741824",
            "--nofile=128",
            "--core=0",
            "--fsize=1073741824",
            "--cpu=7200",
            "--",
            BWRAP,
        ])
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--new-session",
            "--die-with-parent",
        ]);
        if network {
            c.arg("--share-net");
            for name in [
                "/etc/resolv.conf",
                "/etc/hosts",
                "/etc/nsswitch.conf",
                "/etc/gai.conf",
                "/etc/ssl/certs",
                "/usr/share/ca-certificates",
                "/etc/ssl/openssl.cnf",
            ] {
                c.args(["--ro-bind-try", name, name]);
            }
        }
        for name in [
            "/lib",
            "/lib64",
            "/usr/lib",
            "/usr/lib64",
            "/etc/ld.so.cache",
            "/dev/null",
            "/dev/urandom",
        ] {
            c.args(["--ro-bind-try", name, name]);
        }
        for binding in files {
            if !binding.file.is_file()
                || binding.writable && binding.file.symlink_metadata()?.is_symlink()
            {
                return Err(io::Error::other("invalid FFmpeg file binding"));
            }
            c.arg(if binding.writable {
                "--bind"
            } else {
                "--ro-bind"
            })
            .arg(binding.file)
            .arg(binding.target);
        }
        c.arg("--ro-bind").arg(bin).arg("/ffmpeg").args([
            "--remount-ro",
            "/",
            "--chdir",
            "/",
            "--",
            "/ffmpeg",
        ]);
        c
    } else {
        Command::new(bin)
    };
    // Never pass provider credentials, proxy settings, FFREPORT or service
    // environment variables on to a decoder.
    cmd.env_clear()
        .env("LANG", "C")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

pub fn pipe(bin: &Path) -> io::Result<tokio::process::Command> {
    Ok(worker(bin, false, &[], sandboxed())?.into())
}

fn build(bin: &Path, network: bool, files: &[Binding<'_>], isolate: bool) -> io::Result<Command> {
    let mut cmd = worker(bin, network, files, isolate)?;
    cmd.args([
            "-nostdin",
            "-max_alloc",
            "67108864",
            "-filter_threads",
            "2",
            "-threads",
            "2",
        ]);
    Ok(cmd)
}

pub fn files(bin: &Path, files: &[Binding<'_>]) -> io::Result<tokio::process::Command> {
    Ok(build(bin, false, files, sandboxed())?.into())
}

pub fn local(bin: &Path, file: &Path) -> io::Result<(Command, PathBuf)> {
    let input = Binding {
        file,
        target: "/input",
        writable: false,
    };
    let cmd = build(bin, false, std::slice::from_ref(&input), sandboxed())?;
    Ok((cmd, input.path().to_owned()))
}

pub fn internet(bin: &Path, url: &str) -> io::Result<tokio::process::Command> {
    crate::outbound::url(url).map_err(io::Error::other)?;
    let mut cmd = build(bin, true, &[], sandboxed())?;
    cmd.args(["-rw_timeout", "20000000"]);
    Ok(cmd.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_commands_do_not_inherit_the_server_environment() {
        let bin = Path::new("/usr/bin/ffmpeg");
        for isolated in [false, true] {
            let cmd = build(bin, false, &[], isolated).unwrap();
            assert_eq!(cmd.get_envs().count(), 2);
            assert!(!cmd.get_args().any(|arg| arg == "--share-net"));
        }
        assert!(internet(bin, "file:///tmp/example").is_err());
        assert!(internet(bin, "http://127.0.0.1/").is_err());
    }

    #[tokio::test]
    #[ignore = "requires Linux, user namespaces, Bubblewrap, prlimit and FFmpeg"]
    async fn sandbox_playback() {
        use crate::stream::{self, Carry, Input, Plan};
        let bin = Path::new("/usr/bin/ffmpeg");
        configure(bin, true).unwrap();
        let dir =
            std::env::temp_dir().join(format!("trill-worker-{}", crate::security::random_hex(12)));
        std::fs::create_dir(&dir).unwrap();
        let mp3 = dir.join("sample track.mp3");
        std::fs::File::create_new(&mp3).unwrap();
        let out = Binding {
            file: &mp3,
            target: "/output",
            writable: true,
        };
        let mut cmd = files(bin, std::slice::from_ref(&out)).unwrap();
        let status = cmd
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-f",
                "mp3",
            ])
            .arg(out.path())
            .stderr(Stdio::inherit())
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let plan = Plan::Passthrough {
            input: Input::File(mp3.clone()),
            seek_ms: 300,
            carry: Carry::Mp3,
        };
        let (_, _, mut rx) = stream::open(plan, Some(bin.to_owned())).await.unwrap();
        let mut bytes = 0;
        while let Some(chunk) = rx.recv().await {
            bytes += chunk.unwrap().len();
        }
        assert!(bytes > 1000, "local MP3 seek produced no audio");

        // A valid but unbound input is invisible, even by absolute path.
        let mut hidden = files(bin, &[]).unwrap();
        assert!(
            !hidden
                .arg("-i")
                .arg(&mp3)
                .args(["-f", "null", "-"])
                .status()
                .await
                .unwrap()
                .success()
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut isolated = files(bin, &[]).unwrap();
        let endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
        let status = isolated
            .args(["-rw_timeout", "500000", "-i", &endpoint, "-f", "null", "-"])
            .status()
            .await
            .unwrap();
        assert!(!status.success());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        std::fs::remove_file(mp3).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
