//! One launch policy for media workers: Trill's own audio worker
//! (`trill --audio-job`) and standalone LAME. Select it once, before
//! accepting requests. Never retry a failed job outside its sandbox.
//!
//! Workers never get the network: the parent fetches internet audio and
//! hands it over on a pipe, and a library job sees only its one file.
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const LAME: &str = "/usr/bin/lame";
const BWRAP: &str = "/usr/bin/bwrap";
const PRLIMIT: &str = "/usr/bin/prlimit";
static SANDBOX: OnceLock<bool> = OnceLock::new();

/// The worker binary: Trill itself. Tests run as the test harness, so they
/// use the built `trill` instead.
pub fn exe() -> io::Result<PathBuf> {
    if cfg!(test) {
        return Ok(Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/trill"));
    }
    match PINNED.get() {
        Some(path) => Ok(path.clone()),
        None => std::env::current_exe(),
    }
}

static PINNED: OnceLock<PathBuf> = OnceLock::new();

/// Keep a copy of this very executable in `dir` for workers to run. A
/// rebuild replaces the file the server started from, and Linux then names
/// it "… (deleted)": a path no sandbox can bind, so every worker job (seeking
/// into an MP3, decoding, transcoding) would fail until a restart. A hard
/// link keeps the running build's file alive; a copy where a link can't be
/// made. Copies left by servers that have since stopped are removed.
pub fn pin_exe(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    let pid = std::process::id();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let Some(other) = name.to_str().and_then(|n| n.strip_prefix("trill-")).and_then(|n| n.parse::<u32>().ok()) else { continue };
        if other == pid || !Path::new(&format!("/proc/{other}")).exists() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let pinned = dir.join(format!("trill-{pid}"));
    if std::fs::hard_link(std::env::current_exe()?, &pinned).is_err() {
        std::fs::copy("/proc/self/exe", &pinned)?;
        std::fs::set_permissions(&pinned, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = PINNED.set(pinned);
    Ok(())
}

pub fn configure_workers(required: bool) -> io::Result<()> {
    let exe = exe()?;
    let available = cfg!(target_os = "linux")
        && Path::new(BWRAP).is_file()
        && Path::new(PRLIMIT).is_file()
        && worker(&exe, &[], true)?.arg("--version").status().is_ok_and(|status| status.success());
    if !available && required {
        return Err(io::Error::other(
            "Media sandbox required but unavailable. Check bwrap, prlimit and user namespaces",
        ));
    }
    if available {
        tracing::info!("Media sandbox active");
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

fn worker(bin: &Path, files: &[Binding<'_>], isolate: bool) -> io::Result<Command> {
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
                return Err(io::Error::other("invalid media file binding"));
            }
            c.arg(if binding.writable {
                "--bind"
            } else {
                "--ro-bind"
            })
            .arg(binding.file)
            .arg(binding.target);
        }
        // The process limit is set inside the sandbox: outside it, it would
        // count every process of the server's account. Workers are
        // single-threaded, so a fork bomb stops at a handful.
        c.arg("--ro-bind").arg(PRLIMIT).arg("/prlimit");
        c.arg("--ro-bind").arg(bin).arg("/worker").args([
            "--remount-ro",
            "/",
            "--chdir",
            "/",
            "--",
            "/prlimit",
            "--nproc=32",
            "--",
            "/worker",
        ]);
        c
    } else {
        Command::new(bin)
    };
    // Never pass provider credentials, proxy settings or service environment
    // variables on to a decoder.
    cmd.env_clear()
        .env("LANG", "C")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

/// A worker that sees only pipes.
pub fn pipe(bin: &Path) -> io::Result<tokio::process::Command> {
    Ok(worker(bin, &[], sandboxed())?.into())
}

/// Trill's own worker for one library file: the file read-only, no network.
/// A hostile file can then only crash the worker.
pub fn decoder(exe: &Path, file: &Path) -> io::Result<(Command, PathBuf)> {
    let input = Binding {
        file,
        target: "/input",
        writable: false,
    };
    let cmd = worker(exe, std::slice::from_ref(&input), sandboxed())?;
    Ok((cmd, input.path().to_owned()))
}

/// A worker that sees these files, and nothing else of the filesystem.
pub fn bound(bin: &Path, files: &[Binding<'_>]) -> io::Result<Command> {
    worker(bin, files, sandboxed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_commands_do_not_inherit_the_server_environment() {
        for isolated in [false, true] {
            let cmd = worker(Path::new("/usr/bin/lame"), &[], isolated).unwrap();
            assert_eq!(cmd.get_envs().count(), 2);
            assert!(!cmd.get_args().any(|arg| arg == "--share-net"));
        }
    }

    /// The sandbox, with Python as a stand-in worker: a bound file is
    /// readable, an unbound one isn't, and there's no network.
    #[test]
    #[ignore = "requires Linux, user namespaces, Bubblewrap, prlimit and Python"]
    fn sandbox_isolation() {
        let python = Path::new("/usr/bin/python3");
        let dir = std::env::temp_dir().join(format!("trill-worker-{}", crate::security::random_hex(12)));
        std::fs::create_dir(&dir).unwrap();
        let (seen, hidden) = (dir.join("seen"), dir.join("hidden"));
        std::fs::write(&seen, b"x").unwrap();
        std::fs::write(&hidden, b"x").unwrap();
        let input = Binding { file: &seen, target: "/input", writable: false };
        let run = |code: String| {
            worker(python, std::slice::from_ref(&input), true).unwrap().args(["-c", &code]).status().unwrap().success()
        };
        assert!(run("open('/input').read()".into()));
        assert!(!run(format!("open({:?}).read()", hidden.display().to_string())));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(!run(format!("import socket; socket.create_connection(('127.0.0.1', {}), 1)", addr.port())));
        assert!(!run("open('/proc/1/environ').read()".into()));
        assert!(!run("open('/input', 'a').write('x')".into()));
        // A fork bomb is capped, and the cap can't be raised.
        assert!(run("import os\ntry:\n    [os.fork() or os._exit(0) for _ in range(64)]\nexcept OSError: pass\nelse: raise SystemExit(1)".into()));
        assert!(!run("import resource; resource.setrlimit(resource.RLIMIT_NPROC, (4096, 4096))".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
