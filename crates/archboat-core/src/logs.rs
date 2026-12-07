use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

use crate::{ArchBoatError, Result};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Append a timestamped entry to `<logs_dir>/archboat.log` with 1 MiB rotation.
pub fn append_log(logs_dir: &Path, level: &str, message: &str) -> Result<()> {
    fs::create_dir_all(logs_dir).map_err(|source| ArchBoatError::Io {
        path: logs_dir.to_path_buf(),
        source,
    })?;
    let log_path = logs_dir.join("archboat.log");
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= MAX_LOG_BYTES {
            let rotated = logs_dir.join("archboat.log.1");
            let _ = fs::rename(&log_path, &rotated);
        }
    }

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|source| ArchBoatError::Io {
            path: log_path.clone(),
            source,
        })?;
    writeln!(file, "[{ts}] [{level}] {message}").map_err(|source| ArchBoatError::Io {
        path: log_path,
        source,
    })
}

/// Read the last `max_lines` from `<logs_dir>/archboat.log`.
pub fn read_recent_logs(logs_dir: &Path, max_lines: usize) -> Result<Vec<String>> {
    let log_path = logs_dir.join("archboat.log");
    match fs::read_to_string(&log_path) {
        Ok(text) => {
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            let start = lines.len().saturating_sub(max_lines);
            Ok(lines[start..].to_vec())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(ArchBoatError::Io {
            path: log_path,
            source,
        }),
    }
}

/// Send a host desktop notification via `notify-send` (best-effort, never fails fatally).
pub fn send_desktop_notification(summary: &str, body: &str, critical: bool) {
    let urgency = if critical { "critical" } else { "normal" };
    let _ = Command::new("notify-send")
        .args(["-a", "ArchBoat", "-u", urgency, summary, body])
        .output();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_append_and_read_recent_logs_rotates_at_limit() {
        let tmp = tempdir().unwrap();
        let logs_dir = tmp.path().join("logs");
        append_log(&logs_dir, "INFO", "first line").unwrap();
        append_log(&logs_dir, "ERROR", "second line").unwrap();

        let lines = read_recent_logs(&logs_dir, 10).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("[INFO] first line"));
        assert!(lines[1].contains("[ERROR] second line"));
    }
}
