//! Lightweight diagnostic logger appending to `%APPDATA%\PostalAce\postalace.log`
//! with automatic single-backup rotation so long-running counter PCs never grow
//! an unbounded log file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Rotate `postalace.log` -> `postalace.log.old` once it exceeds 2 MiB.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Returns `%APPDATA%\PostalAce\postalace.log` (or the platform config dir equivalent).
pub fn log_path() -> Option<PathBuf> {
    crate::config::config_dir().map(|dir| dir.join("postalace.log"))
}

/// Appends one line to `postalace.log` (best effort; never fails the caller).
pub fn append(msg: &str) {
    let Some(path) = log_path() else {
        return;
    };
    append_to(&path, msg, MAX_LOG_BYTES);
}

fn append_to(path: &Path, msg: &str, max_bytes: u64) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(path).is_ok_and(|m| m.len() >= max_bytes) {
        let mut rotated = path.as_os_str().to_os_string();
        rotated.push(".old");
        let rotated = PathBuf::from(rotated);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, &rotated);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_log_when_exceeding_max_bytes() {
        let dir = std::env::temp_dir().join(format!("postalace_log_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("postalace.log");

        append_to(&path, "first-line-of-log", 16);
        assert!(path.exists());
        assert!(!dir.join("postalace.log.old").exists());

        append_to(&path, "second-line", 16);
        assert_eq!(
            fs::read_to_string(dir.join("postalace.log.old"))
                .unwrap()
                .trim(),
            "first-line-of-log"
        );
        assert_eq!(fs::read_to_string(&path).unwrap().trim(), "second-line");

        let _ = fs::remove_dir_all(&dir);
    }
}
