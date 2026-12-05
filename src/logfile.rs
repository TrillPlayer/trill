//! A size-capped log file: when it reaches its limit it is renamed to
//! `<name>.1` (replacing the previous one) and a new file is started, so the
//! log never takes more than about twice the limit.

use parking_lot::Mutex;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

struct Inner {
    path: PathBuf,
    max: u64,
    file: File,
    len: u64,
}

#[derive(Clone)]
pub struct LogFile(Arc<Mutex<Inner>>);

impl LogFile {
    pub fn open(path: &Path, max_bytes: u64) -> io::Result<LogFile> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let len = file.metadata()?.len();
        let mut inner = Inner { path: path.to_path_buf(), max: max_bytes.max(64 * 1024), file, len };
        if inner.len >= inner.max {
            inner.rotate()?;
        }
        Ok(LogFile(Arc::new(Mutex::new(inner))))
    }
}

impl Inner {
    fn rotate(&mut self) -> io::Result<()> {
        let mut old = self.path.clone().into_os_string();
        old.push(".1");
        std::fs::rename(&self.path, old)?;
        self.file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.len = 0;
        Ok(())
    }
}

impl Write for LogFile {
    /// Each tracing event arrives as one write, so rotation falls between lines.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut inner = self.0.lock();
        if inner.len >= inner.max {
            // If rotation fails (e.g. the directory became read-only), keep
            // appending rather than lose the log.
            let _ = inner.rotate();
        }
        inner.file.write_all(buf)?;
        inner.len += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.lock().file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_at_the_limit() {
        let dir = std::env::temp_dir().join(format!("trill-logfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("server.log");
        let mut log = LogFile::open(&path, 64 * 1024).unwrap();
        let line = [b'x'; 1024];
        for _ in 0..64 {
            log.write_all(&line).unwrap();
        }
        assert!(!dir.join("server.log.1").exists());
        log.write_all(&line).unwrap();
        assert_eq!(std::fs::metadata(dir.join("server.log.1")).unwrap().len(), 64 * 1024);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1024);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
