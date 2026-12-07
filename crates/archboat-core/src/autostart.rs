use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::session::is_live_unix_socket;
use crate::{ArchBoatError, Result};

const SERVICE_NAME: &str = "archboat-container.service";

/// Render the user systemd service unit for ArchBoat container autostart.
pub fn render_systemd_unit(archboat_bin: &Path) -> String {
    let bin = archboat_bin.display();
    format!(
        r#"[Unit]
Description=ArchBoat Persistent Arch Container
After=graphical-session.target pipewire-pulse.service
PartOf=graphical-session.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={bin} start --wait-for-session
ExecStop={bin} stop

[Install]
WantedBy=graphical-session.target
"#
    )
}

fn find_live_wayland_socket(rt_dir: &Path) -> Option<PathBuf> {
    if let Ok(wd) = std::env::var("WAYLAND_DISPLAY") {
        let wd = wd.trim();
        if !wd.is_empty() {
            let candidate = rt_dir.join(wd);
            if is_live_unix_socket(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(rt_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
                .unwrap_or(false)
        })
        .collect();
    entries.sort();
    entries.into_iter().find(|p| is_live_unix_socket(p))
}

/// Wait up to `timeout` until both a live Wayland socket and `$XDG_RUNTIME_DIR/pulse/native` exist.
pub fn wait_for_session_sockets(rt_dir: &Path, timeout: Duration) -> Result<PathBuf> {
    let deadline = Instant::now() + timeout;
    let pulse_sock = rt_dir.join("pulse/native");

    loop {
        if let Some(wl_sock) = find_live_wayland_socket(rt_dir) {
            if is_live_unix_socket(&pulse_sock) {
                return Ok(wl_sock);
            }
        }
        if Instant::now() >= deadline {
            return Err(ArchBoatError::Environment(format!(
                "Timed out after {}s waiting for live Wayland and PulseAudio sockets in '{}'",
                timeout.as_secs_f64(),
                rt_dir.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Enable or disable `~/.config/systemd/user/archboat-container.service`.
pub fn set_autostart(
    systemd_user_dir: &Path,
    archboat_bin: &Path,
    enable: bool,
    run_systemctl: bool,
) -> Result<()> {
    let unit_path = systemd_user_dir.join(SERVICE_NAME);
    if enable {
        fs::create_dir_all(systemd_user_dir).map_err(|source| ArchBoatError::Io {
            path: systemd_user_dir.to_path_buf(),
            source,
        })?;
        fs::write(&unit_path, render_systemd_unit(archboat_bin)).map_err(|source| {
            ArchBoatError::Io {
                path: unit_path.clone(),
                source,
            }
        })?;
        if run_systemctl {
            run_systemctl_user(&["daemon-reload"])?;
            run_systemctl_user(&["enable", SERVICE_NAME])?;
        }
    } else {
        if run_systemctl {
            let _ = run_systemctl_user(&["disable", SERVICE_NAME]);
        }
        if unit_path.exists() {
            fs::remove_file(&unit_path).map_err(|source| ArchBoatError::Io {
                path: unit_path.clone(),
                source,
            })?;
        }
        if run_systemctl {
            let _ = run_systemctl_user(&["daemon-reload"]);
        }
    }
    Ok(())
}

fn run_systemctl_user(args: &[&str]) -> Result<()> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|source| ArchBoatError::Io {
            path: PathBuf::from("systemctl"),
            source,
        })?;
    if !out.status.success() {
        return Err(ArchBoatError::Environment(format!(
            "systemctl --user {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Query whether the user autostart service is enabled.
pub fn is_autostart_enabled(systemd_user_dir: &Path) -> bool {
    let wants_link = systemd_user_dir
        .join("graphical-session.target.wants")
        .join(SERVICE_NAME);
    if wants_link.exists() {
        return true;
    }
    Command::new("systemctl")
        .args(["--user", "is-enabled", SERVICE_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    #[test]
    fn test_systemd_unit_waits_for_graphical_session_and_includes_install_section() {
        let unit = render_systemd_unit(Path::new("/usr/bin/archboat"));
        assert!(unit.contains("[Unit]"));
        assert!(unit.contains("After=graphical-session.target pipewire-pulse.service"));
        assert!(unit.contains("PartOf=graphical-session.target"));
        assert!(unit.contains("[Service]"));
        assert!(unit.contains("ExecStart=/usr/bin/archboat start --wait-for-session"));
        assert!(unit.contains("ExecStop=/usr/bin/archboat stop"));
        assert!(unit.contains("[Install]"));
        assert!(unit.contains("WantedBy=graphical-session.target"));
    }

    #[test]
    fn test_wait_for_session_sockets_succeeds_once_wayland_and_pulse_appear() {
        let tmp = tempdir().unwrap();
        let rt = tmp.path().join("rt");
        std::fs::create_dir_all(&rt).unwrap();

        let rt_clone = rt.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            std::fs::create_dir_all(rt_clone.join("pulse")).unwrap();
            let _wl = UnixListener::bind(rt_clone.join("wayland-1")).unwrap();
            let _ps = UnixListener::bind(rt_clone.join("pulse/native")).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        });

        let found_wl = wait_for_session_sockets(&rt, Duration::from_secs(2)).unwrap();
        assert_eq!(found_wl, rt.join("wayland-1"));
        handle.join().unwrap();
    }

    #[test]
    fn test_wait_for_session_sockets_times_out_cleanly() {
        let tmp = tempdir().unwrap();
        let rt = tmp.path().join("rt-empty");
        std::fs::create_dir_all(&rt).unwrap();

        let err = wait_for_session_sockets(&rt, Duration::from_millis(150)).unwrap_err();
        assert!(err.to_string().contains("Timed out") || err.to_string().contains("socket"));
    }

    #[test]
    fn test_set_autostart_writes_and_removes_unit_without_calling_systemctl() {
        let tmp = tempdir().unwrap();
        let systemd_dir = tmp.path().join("systemd/user");
        set_autostart(&systemd_dir, Path::new("/usr/bin/archboat"), true, false).unwrap();
        let unit = systemd_dir.join(SERVICE_NAME);
        assert!(unit.exists());
        let text = std::fs::read_to_string(&unit).unwrap();
        assert!(text.contains("WantedBy=graphical-session.target"));

        set_autostart(&systemd_dir, Path::new("/usr/bin/archboat"), false, false).unwrap();
        assert!(!unit.exists());
    }
}
