//! Logging to stderr and to a bounded, rotating file: 5 MB, and three
//! rotated copies before it (20 MB at most), in the state dir, or in
//! `~/Library/Logs/<brand>` on macOS (`config::default_log_dir`). Nothing
//! about the user's traffic is ever logged; targets and gateways are,
//! because the operator needs them to debug a probe.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const KEEP: usize = 3;

struct FileSink {
    path: PathBuf,
    file: File,
    written: u64,
    max_bytes: u64,
}

impl FileSink {
    fn open(path: &Path) -> std::io::Result<FileSink> {
        Self::open_with_limit(path, MAX_BYTES)
    }

    fn open_with_limit(path: &Path, max_bytes: u64) -> std::io::Result<FileSink> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(FileSink {
            path: path.to_path_buf(),
            file,
            written,
            max_bytes,
        })
    }

    fn rotate(&mut self) {
        let _ = self.file.flush();
        for i in (1..KEEP).rev() {
            let from = self.path.with_extension(format!("log.{i}"));
            let to = self.path.with_extension(format!("log.{}", i + 1));
            let _ = fs::rename(&from, &to);
        }
        let _ = fs::rename(&self.path, self.path.with_extension("log.1"));
        if let Ok(f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            self.file = f;
            self.written = 0;
        }
    }

    fn write_line(&mut self, line: &str) {
        if self.written + line.len() as u64 > self.max_bytes {
            self.rotate();
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }
}

struct Logger {
    stderr: env_logger::Logger,
    file: Mutex<Option<FileSink>>,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.stderr.enabled(metadata)
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.stderr.log(record);
        if let Ok(mut guard) = self.file.lock() {
            if let Some(sink) = guard.as_mut() {
                let ts = hopsense_core::wire::unix_now();
                let line = format!(
                    "{ts} {:5} {}: {}\n",
                    record.level(),
                    record.target(),
                    record.args()
                );
                sink.write_line(&line);
            }
        }
    }

    fn flush(&self) {
        self.stderr.flush();
        if let Ok(mut guard) = self.file.lock() {
            if let Some(sink) = guard.as_mut() {
                let _ = sink.file.flush();
            }
        }
    }
}

pub fn init(level: &str, file: Option<&Path>) {
    let filter = level.parse::<LevelFilter>().unwrap_or(LevelFilter::Info);
    let stderr = env_logger::Builder::new()
        .filter_level(filter)
        .format_timestamp_secs()
        .build();
    let file_sink = file.and_then(|p| match FileSink::open(p) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("log file {}: {e}", p.display());
            None
        }
    });
    let logger = Logger {
        stderr,
        file: Mutex::new(file_sink),
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(filter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_rotates_at_its_limit_and_keeps_three_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.log");
        let mut sink = FileSink::open_with_limit(&path, 1000).unwrap();
        let line = "x".repeat(99) + "\n";
        for _ in 0..45 {
            sink.write_line(&line); // 4500 bytes: four rotations
        }
        assert!(path.with_extension("log.1").exists());
        assert!(path.with_extension("log.2").exists());
        assert!(
            path.with_extension("log.3").exists(),
            "KEEP = 3 rotated files"
        );
        assert!(!path.with_extension("log.4").exists(), "never a fourth");
        assert!(
            std::fs::metadata(&path).unwrap().len() <= 1000,
            "the live file stays under the limit"
        );
        // Reopening continues from the file's size, so the cap holds
        // across restarts.
        let sink = FileSink::open_with_limit(&path, 1000).unwrap();
        assert_eq!(sink.written, std::fs::metadata(&path).unwrap().len());
    }
}
