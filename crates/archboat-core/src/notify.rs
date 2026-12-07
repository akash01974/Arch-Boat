use std::path::Path;
use std::process::Command;

use crate::logs::append_log;

/// Record a headless launch failure in `archboat.log` and dispatch a desktop notification
/// via `notify-send` (`Change 6`).
pub fn notify_launch_failure(logs_dir: &Path, app_id: &str, err_summary: &str) {
    notify_launch_failure_with(logs_dir, app_id, err_summary, |args| {
        let _ = Command::new("notify-send").args(args).status();
    });
}

/// Testable core for [`notify_launch_failure`].
pub fn notify_launch_failure_with<F>(
    logs_dir: &Path,
    app_id: &str,
    err_summary: &str,
    mut send_notification: F,
) where
    F: FnMut(&[String]),
{
    let log_msg = format!(
        "Failed to launch '{app_id}': {err_summary}. Check 'archboat logs' for details."
    );
    let _ = append_log(logs_dir, "ERROR", &log_msg);

    let title = format!("ArchBoat: Failed to launch {app_id}");
    let body = format!("{err_summary}\nRun 'archboat logs' for details.");
    let args = vec![
        "-a".to_string(),
        "ArchBoat".to_string(),
        "-u".to_string(),
        "critical".to_string(),
        "-i".to_string(),
        "dialog-error".to_string(),
        title,
        body,
    ];
    send_notification(&args);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::read_recent_logs;
    use tempfile::tempdir;

    #[test]
    fn test_launch_failure_logs_and_invokes_notifier() {
        let tmp = tempdir().unwrap();
        let logs_dir = tmp.path().join("logs");
        let mut captured: Vec<Vec<String>> = Vec::new();

        notify_launch_failure_with(
            &logs_dir,
            "firefox",
            "container 'archboat' is missing",
            |args| captured.push(args.to_vec()),
        );

        let lines = read_recent_logs(&logs_dir, 10).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("ERROR"));
        assert!(lines[0].contains("firefox"));
        assert!(lines[0].contains("archboat logs"));

        assert_eq!(captured.len(), 1);
        assert!(captured[0].contains(&"-a".to_string()));
        assert!(captured[0].contains(&"ArchBoat".to_string()));
        assert!(captured[0].contains(&"critical".to_string()));
        assert!(captured[0].iter().any(|a| a.contains("firefox")));
    }
}
