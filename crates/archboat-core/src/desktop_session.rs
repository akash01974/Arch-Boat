use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{Config, PackagesManifest, Paths};
use crate::docker::{
    check_free_disk_gate, current_uid_gid, docker_root_dir, inspect_container, DockerCli,
};
use crate::lifecycle::{start, StartOptions};
use crate::logs::append_log;
use crate::packages::{build_pacman_install_args, EST_PACKAGE_OP_BYTES};
use crate::session::is_live_unix_socket;
use crate::{ArchBoatError, Result};

/// Minimum and maximum supported virtual desktop dimensions.
pub const MIN_DESKTOP_WIDTH: u32 = 640;
pub const MAX_DESKTOP_WIDTH: u32 = 7680;
pub const MIN_DESKTOP_HEIGHT: u32 = 480;
pub const MAX_DESKTOP_HEIGHT: u32 = 4320;

/// Container-side directory and Unix socket path for TigerVNC `Xvnc :99`.
pub const CONTAINER_DESKTOP_DIR: &str = "/tmp/runtime/desktop";
pub const CONTAINER_VNC_SOCKET: &str = "/tmp/runtime/desktop/vnc.sock";
pub const DESKTOP_DISPLAY: &str = ":99";
pub const DESKTOP_BACKEND_NAME: &str = "TigerVNC Xvnc + XFCE4";

/// Arch Linux packages required for the TigerVNC + XFCE4 desktop environment.
pub const DESKTOP_XFCE_PACKAGES: &[&str] = &[
    "tigervnc",
    "xfce4-session",
    "xfwm4",
    "xfce4-panel",
    "xfdesktop",
    "xfce4-settings",
    "xfce4-terminal",
    "thunar",
    "noto-fonts",
    "xclip",
    "xorg-xrandr",
    "socat",
    "dbus",
    "adwaita-icon-theme",
];

/// Runtime status of the ArchBoat XFCE4 + TigerVNC virtual desktop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopStatus {
    pub installed: bool,
    pub running: bool,
    pub socket_ready: bool,
    pub host_socket_path: Option<PathBuf>,
    pub resolution: String,
    pub backend: String,
    pub gpu_renderer: Option<String>,
    pub audio_ready: bool,
}

/// Validate a `<W>x<H>` resolution string within `640..=7680` x `480..=4320`.
pub fn validate_resolution(res: &str) -> Result<(u32, u32)> {
    let trimmed = res.trim();
    let (w_str, h_str) = trimmed.split_once('x').ok_or_else(|| {
        ArchBoatError::Environment(format!(
            "Invalid desktop resolution '{res}': expected '<W>x<H>' (e.g. 1280x800)"
        ))
    })?;

    if w_str.is_empty()
        || h_str.is_empty()
        || !w_str.chars().all(|c| c.is_ascii_digit())
        || !h_str.chars().all(|c| c.is_ascii_digit())
    {
        return Err(ArchBoatError::Environment(format!(
            "Invalid desktop resolution '{res}': width and height must be positive integers"
        )));
    }

    let w: u32 = w_str.parse().map_err(|_| {
        ArchBoatError::Environment(format!("Invalid desktop resolution width in '{res}'"))
    })?;
    let h: u32 = h_str.parse().map_err(|_| {
        ArchBoatError::Environment(format!("Invalid desktop resolution height in '{res}'"))
    })?;

    if !(MIN_DESKTOP_WIDTH..=MAX_DESKTOP_WIDTH).contains(&w)
        || !(MIN_DESKTOP_HEIGHT..=MAX_DESKTOP_HEIGHT).contains(&h)
    {
        return Err(ArchBoatError::Environment(format!(
            "Desktop resolution '{w}x{h}' out of bounds (supported: {MIN_DESKTOP_WIDTH}..={MAX_DESKTOP_WIDTH} x {MIN_DESKTOP_HEIGHT}..={MAX_DESKTOP_HEIGHT})"
        )));
    }

    Ok((w, h))
}

/// Ensure the host desktop socket directory exists with `0700` permissions.
pub fn ensure_desktop_dir(desktop_dir: &Path) -> Result<()> {
    fs::create_dir_all(desktop_dir).map_err(|source| ArchBoatError::Io {
        path: desktop_dir.to_path_buf(),
        source,
    })?;
    fs::set_permissions(desktop_dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
        ArchBoatError::Io {
            path: desktop_dir.to_path_buf(),
            source,
        }
    })?;
    Ok(())
}

/// Build the `Xvnc :99` argument vector.
pub fn build_xvnc_args(width: u32, height: u32) -> Vec<String> {
    vec![
        "Xvnc".to_string(),
        DESKTOP_DISPLAY.to_string(),
        "-rfbunixpath".to_string(),
        CONTAINER_VNC_SOCKET.to_string(),
        "-rfbunixmode".to_string(),
        "0600".to_string(),
        "-SecurityTypes".to_string(),
        "None".to_string(),
        "-AcceptSetDesktopSize=1".to_string(),
        "-geometry".to_string(),
        format!("{width}x{height}"),
        "-localhost".to_string(),
    ]
}

/// Build the `dbus-run-session startxfce4` command, optionally wrapped in `/usr/local/bin/prime`.
///
/// Explicitly unsets `WAYLAND_DISPLAY` and pins `GDK_BACKEND=x11` / `QT_QPA_PLATFORM=xcb` so
/// XFCE4 and its apps render inside `Xvnc :99` rather than leaking onto the host Wayland session.
pub fn build_xfce_launch_cmd(use_prime: bool) -> Vec<String> {
    let mut cmd = vec![
        "env".to_string(),
        "-u".to_string(),
        "WAYLAND_DISPLAY".to_string(),
        "GDK_BACKEND=x11".to_string(),
        "QT_QPA_PLATFORM=xcb".to_string(),
        "SDL_VIDEODRIVER=x11".to_string(),
    ];
    if use_prime {
        cmd.push("/usr/local/bin/prime".to_string());
    }
    cmd.push("dbus-run-session".to_string());
    cmd.push("startxfce4".to_string());
    cmd
}

/// Build `xrandr --fb <W>x<H>` arguments for live resolution updates.
pub fn build_xrandr_fb_args(width: u32, height: u32) -> Vec<String> {
    vec![
        "xrandr".to_string(),
        "--fb".to_string(),
        format!("{width}x{height}"),
    ]
}

/// Build the `xrandr` shell command for live resolution updates on TigerVNC `Xvnc`.
///
/// Uses `xrandr -s <W>x<H>` when the mode already exists, or registers and activates
/// a custom RandR mode on `VNC-0` so shrinking either dimension succeeds without `BadValue`.
pub fn build_xrandr_resize_cmd(width: u32, height: u32) -> Vec<String> {
    let mode = format!("{width}x{height}");
    let script = format!(
        "xrandr -s {mode} 2>/dev/null || {{ \
            xrandr --newmode \"{mode}\" 0 {width} {width} {width} {width} {height} {height} {height} {height} 2>/dev/null || true; \
            xrandr --addmode VNC-0 \"{mode}\" 2>/dev/null || true; \
            xrandr --output VNC-0 --mode \"{mode}\"; \
        }}"
    );
    vec!["sh".to_string(), "-c".to_string(), script]
}

/// Build `docker exec` arguments for desktop session commands running as `dev`.
pub fn build_desktop_exec_args(
    container_name: &str,
    uid: u32,
    gid: u32,
    detached: bool,
    with_display: bool,
    cmd: &[String],
) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    if detached {
        args.push("-d".to_string());
    }
    args.push("--user".to_string());
    args.push(format!("{uid}:{gid}"));
    args.push("-e".to_string());
    args.push("XDG_RUNTIME_DIR=/tmp/runtime".to_string());
    args.push("-e".to_string());
    args.push("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native".to_string());
    if with_display {
        args.push("-e".to_string());
        args.push(format!("DISPLAY={DESKTOP_DISPLAY}"));
        args.push("-e".to_string());
        args.push("WAYLAND_DISPLAY=".to_string());
        args.push("-e".to_string());
        args.push("GDK_BACKEND=x11".to_string());
    }
    args.push(container_name.to_string());
    args.extend(cmd.iter().cloned());
    args
}

/// Parse `OpenGL renderer string:` from `glxinfo -B` output.
pub fn parse_glxinfo_renderer(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("OpenGL renderer string:")
            .map(|val| val.trim().to_string())
            .filter(|val| !val.is_empty())
    })
}

fn docker_exec_dev_status(
    container_name: &str,
    uid: u32,
    gid: u32,
    with_display: bool,
    cmd: &[String],
) -> Result<(i32, String)> {
    let args = build_desktop_exec_args(container_name, uid, gid, false, with_display, cmd);
    let output = Command::new("docker")
        .args(&args)
        .output()
        .map_err(|e| ArchBoatError::DockerCommand {
            command: format!("docker {}", args.join(" ")),
            message: e.to_string(),
        })?;
    let code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok((code, stdout))
}

fn is_xvnc_running(container_name: &str, uid: u32, gid: u32) -> Result<bool> {
    let cmd = vec![
        "pgrep".to_string(),
        "-f".to_string(),
        "[X]vnc :99".to_string(),
    ];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

fn is_container_socket(container_name: &str, uid: u32, gid: u32, path: &str) -> Result<bool> {
    let cmd = vec!["test".to_string(), "-S".to_string(), path.to_string()];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

/// Install the TigerVNC + XFCE4 desktop packages inside the container and enable desktop mode.
pub fn install_desktop(paths: &Paths, cfg: &mut Config) -> Result<()> {
    crate::packages::ensure_packages_mutable(cfg)?;
    start(paths, cfg, &StartOptions::default())?;
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;

    let pkgs: Vec<String> = DESKTOP_XFCE_PACKAGES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let pacman_args = build_pacman_install_args(&pkgs)?;

    let mut exec_args = vec!["exec".to_string(), cfg.container_name.clone()];
    exec_args.extend(pacman_args);
    let code = DockerCli::run_inherit(&exec_args)?;
    if code != 0 {
        return Err(ArchBoatError::PackageCommand {
            command: exec_args.join(" "),
            message: format!("exited with status {code}"),
        });
    }

    let manifest = PackagesManifest {
        pacman: pkgs,
        aur: Vec::new(),
    };
    manifest.save(&paths.desktop_packages_file)?;
    ensure_desktop_dir(&paths.desktop_dir)?;

    cfg.desktop.enabled = true;
    cfg.save(&paths.config_file)?;

    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        "Installed XFCE4 + TigerVNC desktop environment and enabled desktop mode",
    );
    Ok(())
}

/// Disable desktop mode and remove `desktop-packages.toml`.
pub fn uninstall_desktop(paths: &Paths, cfg: &mut Config) -> Result<()> {
    if let Ok(Some(info)) = inspect_container(&cfg.container_name) {
        if info.running {
            let _ = stop_desktop(cfg);
        }
    }

    if paths.desktop_packages_file.exists() {
        fs::remove_file(&paths.desktop_packages_file).map_err(|source| ArchBoatError::Io {
            path: paths.desktop_packages_file.clone(),
            source,
        })?;
    }

    cfg.desktop.enabled = false;
    cfg.save(&paths.config_file)?;

    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        "Disabled desktop mode and removed desktop-packages.toml",
    );
    Ok(())
}

/// Restore `desktop-packages.toml` packages into a newly created container when desktop mode is enabled.
pub fn restore_desktop_packages(paths: &Paths, cfg: &Config) -> Result<()> {
    if !cfg.desktop.enabled {
        return Ok(());
    }
    if cfg.mode == crate::security::OperatingMode::Hardened {
        let _ = append_log(
            &paths.logs_dir,
            "INFO",
            "Skipping desktop package restore in Hardened mode (read-only rootfs)",
        );
        return Ok(());
    }
    let manifest = PackagesManifest::load_or_default(&paths.desktop_packages_file)?;
    if manifest.pacman.is_empty() {
        return Ok(());
    }
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;
    let pacman_args = build_pacman_install_args(&manifest.pacman)?;
    let mut exec_args = vec!["exec".to_string(), cfg.container_name.clone()];
    exec_args.extend(pacman_args);
    let code = DockerCli::run_inherit(&exec_args)?;
    if code != 0 {
        return Err(ArchBoatError::PackageCommand {
            command: exec_args.join(" "),
            message: format!("exited with status {code}"),
        });
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Restored {} desktop package(s) from desktop-packages.toml",
            manifest.pacman.len()
        ),
    );
    Ok(())
}

/// Start `Xvnc :99` and `dbus-run-session startxfce4` inside the container.
pub fn start_desktop(paths: &Paths, cfg: &Config) -> Result<()> {
    let (w, h) = validate_resolution(&cfg.desktop.resolution)?;
    ensure_desktop_dir(&paths.desktop_dir)?;
    start(paths, cfg, &StartOptions::default())?;

    let (uid, gid) = current_uid_gid();

    // Ensure /tmp/runtime/desktop exists inside container with mode 0700.
    let mkdir_cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        format!("mkdir -p {CONTAINER_DESKTOP_DIR} && chmod 0700 {CONTAINER_DESKTOP_DIR}"),
    ];
    DockerCli::run_capture(&build_desktop_exec_args(
        &cfg.container_name,
        uid,
        gid,
        false,
        false,
        &mkdir_cmd,
    ))?;

    if !is_xvnc_running(&cfg.container_name, uid, gid)? {
        // Clear stale locks/sockets before starting Xvnc :99.
        let cleanup_cmd = vec![
            "rm".to_string(),
            "-f".to_string(),
            CONTAINER_VNC_SOCKET.to_string(),
            "/tmp/.X99-lock".to_string(),
            "/tmp/.X11-unix/X99".to_string(),
        ];
        let _ = DockerCli::run_capture(&build_desktop_exec_args(
            &cfg.container_name,
            uid,
            gid,
            false,
            false,
            &cleanup_cmd,
        ));

        let xvnc_cmd = build_xvnc_args(w, h);
        DockerCli::run_capture(&build_desktop_exec_args(
            &cfg.container_name,
            uid,
            gid,
            true,
            false,
            &xvnc_cmd,
        ))?;

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if is_container_socket(&cfg.container_name, uid, gid, CONTAINER_VNC_SOCKET)? {
                break;
            }
            if Instant::now() >= deadline {
                return Err(ArchBoatError::Environment(format!(
                    "Timed out waiting for Xvnc socket '{CONTAINER_VNC_SOCKET}'"
                )));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // Start vncconfig -nowin if present for clipboard sync.
    let vncconfig_cmd = vec![
        "sh".to_string(),
        "-c".to_string(),
        "if command -v vncconfig >/dev/null 2>&1 && ! pgrep -x vncconfig >/dev/null 2>&1; then exec vncconfig -nowin; fi".to_string(),
    ];
    let _ = DockerCli::run_capture(&build_desktop_exec_args(
        &cfg.container_name,
        uid,
        gid,
        true,
        true,
        &vncconfig_cmd,
    ));

    // Start XFCE4 session if not already running.
    let (xfce_code, _) = docker_exec_dev_status(
        &cfg.container_name,
        uid,
        gid,
        false,
        &[
            "pgrep".to_string(),
            "-x".to_string(),
            "xfce4-session".to_string(),
        ],
    )?;
    if xfce_code != 0 {
        let xfce_cmd = build_xfce_launch_cmd(cfg.desktop.use_prime);
        DockerCli::run_capture(&build_desktop_exec_args(
            &cfg.container_name,
            uid,
            gid,
            true,
            true,
            &xfce_cmd,
        ))?;
    }

    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Started XFCE4 desktop on {} ({}x{}, prime={})",
            DESKTOP_DISPLAY, w, h, cfg.desktop.use_prime
        ),
    );
    Ok(())
}

/// Build the shell command to cleanly stop `xfce4-session` and `Xvnc :99` inside the container.
pub fn build_stop_desktop_cmd() -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        format!(
            "pkill -TERM -x xfce4-session >/dev/null 2>&1 || true; \
             pkill -TERM -x vncconfig >/dev/null 2>&1 || true; \
             pkill -TERM -f '[X]vnc :99' >/dev/null 2>&1 || true; \
             i=0; while [ $i -lt 20 ] && pgrep -f '[X]vnc :99' >/dev/null 2>&1; do sleep 0.1; i=$((i+1)); done; \
             pkill -KILL -f '[X]vnc :99' >/dev/null 2>&1 || true; \
             rm -f {CONTAINER_VNC_SOCKET} /tmp/.X99-lock /tmp/.X11-unix/X99"
        ),
    ]
}

/// Cleanly stop `xfce4-session` and `Xvnc :99` inside the container and remove stale sockets/locks.
pub fn stop_desktop(cfg: &Config) -> Result<()> {
    let Some(info) = inspect_container(&cfg.container_name)? else {
        return Ok(());
    };
    if !info.running {
        return Ok(());
    }

    let (uid, gid) = current_uid_gid();
    let stop_cmd = build_stop_desktop_cmd();
    DockerCli::run_capture(&build_desktop_exec_args(
        &cfg.container_name,
        uid,
        gid,
        false,
        false,
        &stop_cmd,
    ))?;
    Ok(())
}

/// Stop and start the virtual desktop session.
pub fn restart_desktop(paths: &Paths, cfg: &Config) -> Result<()> {
    stop_desktop(cfg)?;
    start_desktop(paths, cfg)
}

/// Query installation, Xvnc/XFCE4 runtime, socket, GPU renderer, and audio status.
pub fn desktop_status(paths: &Paths, cfg: &Config) -> Result<DesktopStatus> {
    let installed = paths.desktop_packages_file.is_file();
    let host_sock = paths.desktop_dir.join("vnc.sock");
    let host_sock_live = is_live_unix_socket(&host_sock);

    let container_running = inspect_container(&cfg.container_name)?
        .map(|info| info.running)
        .unwrap_or(false);

    if !container_running {
        return Ok(DesktopStatus {
            installed,
            running: false,
            socket_ready: false,
            host_socket_path: None,
            resolution: cfg.desktop.resolution.clone(),
            backend: DESKTOP_BACKEND_NAME.to_string(),
            gpu_renderer: None,
            audio_ready: false,
        });
    }

    let (uid, gid) = current_uid_gid();
    let running = is_xvnc_running(&cfg.container_name, uid, gid).unwrap_or(false);
    let container_sock_ready =
        is_container_socket(&cfg.container_name, uid, gid, CONTAINER_VNC_SOCKET).unwrap_or(false);
    let socket_ready = host_sock_live || container_sock_ready;
    let host_socket_path = if host_sock_live {
        Some(host_sock)
    } else {
        None
    };

    let gpu_renderer = if running {
        let mut glx_cmd = Vec::new();
        if cfg.desktop.use_prime {
            glx_cmd.push("/usr/local/bin/prime".to_string());
        }
        glx_cmd.push("glxinfo".to_string());
        glx_cmd.push("-B".to_string());
        match docker_exec_dev_status(&cfg.container_name, uid, gid, true, &glx_cmd) {
            Ok((0, out)) => parse_glxinfo_renderer(&out),
            _ => None,
        }
    } else {
        None
    };

    let audio_ready = is_container_socket(
        &cfg.container_name,
        uid,
        gid,
        "/tmp/runtime/pulse-dir/native",
    )
    .unwrap_or(false);

    Ok(DesktopStatus {
        installed,
        running,
        socket_ready,
        host_socket_path,
        resolution: cfg.desktop.resolution.clone(),
        backend: DESKTOP_BACKEND_NAME.to_string(),
        gpu_renderer,
        audio_ready,
    })
}

/// Validate and persist a new desktop resolution, applying it live via `xrandr` if running.
pub fn set_desktop_resolution(paths: &Paths, cfg: &mut Config, res: &str) -> Result<()> {
    let (w, h) = validate_resolution(res)?;
    let normalized = format!("{w}x{h}");
    cfg.desktop.resolution = normalized.clone();
    cfg.save(&paths.config_file)?;

    if let Some(info) = inspect_container(&cfg.container_name)? {
        if info.running {
            let (uid, gid) = current_uid_gid();
            if is_xvnc_running(&cfg.container_name, uid, gid)? {
                let xrandr_cmd = build_xrandr_resize_cmd(w, h);
                DockerCli::run_capture(&build_desktop_exec_args(
                    &cfg.container_name,
                    uid,
                    gid,
                    false,
                    true,
                    &xrandr_cmd,
                ))?;
            }
        }
    }

    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Updated desktop resolution to {normalized}"),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    #[test]
    fn test_validate_resolution_accepts_valid_and_rejects_invalid() {
        assert_eq!(validate_resolution("1280x800").unwrap(), (1280, 800));
        assert_eq!(validate_resolution("1920x1080").unwrap(), (1920, 1080));
        assert_eq!(validate_resolution("640x480").unwrap(), (640, 480));
        assert_eq!(validate_resolution("7680x4320").unwrap(), (7680, 4320));
        assert_eq!(validate_resolution(" 1600x900 ").unwrap(), (1600, 900));

        for bad in [
            "",
            "1280",
            "1280x",
            "x800",
            "1280X800",
            "639x480",
            "640x479",
            "7681x4320",
            "7680x4321",
            "-1280x800",
            "+1280x800",
            "1280x800;rm",
            "1280x800x60",
        ] {
            assert!(
                validate_resolution(bad).is_err(),
                "expected error for '{bad}'"
            );
        }
    }

    #[test]
    fn test_desktop_packages_list_matches_spec() {
        assert_eq!(
            DESKTOP_XFCE_PACKAGES,
            &[
                "tigervnc",
                "xfce4-session",
                "xfwm4",
                "xfce4-panel",
                "xfdesktop",
                "xfce4-settings",
                "xfce4-terminal",
                "thunar",
                "noto-fonts",
                "xclip",
                "xorg-xrandr",
                "socat",
                "dbus",
                "adwaita-icon-theme",
            ]
        );
    }

    #[test]
    fn test_build_xvnc_args_and_xfce_launch_cmd() {
        let xvnc = build_xvnc_args(1920, 1080);
        assert_eq!(
            xvnc,
            vec![
                "Xvnc",
                ":99",
                "-rfbunixpath",
                "/tmp/runtime/desktop/vnc.sock",
                "-rfbunixmode",
                "0600",
                "-SecurityTypes",
                "None",
                "-AcceptSetDesktopSize=1",
                "-geometry",
                "1920x1080",
                "-localhost",
            ]
        );

        assert_eq!(
            build_xfce_launch_cmd(false),
            vec![
                "env",
                "-u",
                "WAYLAND_DISPLAY",
                "GDK_BACKEND=x11",
                "QT_QPA_PLATFORM=xcb",
                "SDL_VIDEODRIVER=x11",
                "dbus-run-session",
                "startxfce4",
            ]
        );
        assert_eq!(
            build_xfce_launch_cmd(true),
            vec![
                "env",
                "-u",
                "WAYLAND_DISPLAY",
                "GDK_BACKEND=x11",
                "QT_QPA_PLATFORM=xcb",
                "SDL_VIDEODRIVER=x11",
                "/usr/local/bin/prime",
                "dbus-run-session",
                "startxfce4",
            ]
        );
        assert_eq!(
            build_xrandr_fb_args(1600, 900),
            vec!["xrandr", "--fb", "1600x900"]
        );
        let resize_cmd = build_xrandr_resize_cmd(1366, 768);
        assert_eq!(resize_cmd[0], "sh");
        assert_eq!(resize_cmd[1], "-c");
        assert!(resize_cmd[2].contains("xrandr -s 1366x768"));
        assert!(resize_cmd[2]
            .contains("xrandr --newmode \"1366x768\" 0 1366 1366 1366 1366 768 768 768 768"));
        assert!(resize_cmd[2].contains("xrandr --addmode VNC-0 \"1366x768\""));
        assert!(resize_cmd[2].contains("xrandr --output VNC-0 --mode \"1366x768\""));
        assert!(!resize_cmd[2].contains("--fb"));
    }

    #[test]
    fn test_build_desktop_exec_args_sets_dev_user_and_env() {
        let cmd = vec!["dbus-run-session".to_string(), "startxfce4".to_string()];
        let args = build_desktop_exec_args("archboat", 1000, 1000, true, true, &cmd);
        assert_eq!(
            args,
            vec![
                "exec",
                "-d",
                "--user",
                "1000:1000",
                "-e",
                "XDG_RUNTIME_DIR=/tmp/runtime",
                "-e",
                "PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native",
                "-e",
                "DISPLAY=:99",
                "-e",
                "WAYLAND_DISPLAY=",
                "-e",
                "GDK_BACKEND=x11",
                "archboat",
                "dbus-run-session",
                "startxfce4",
            ]
        );
    }

    #[test]
    fn test_parse_glxinfo_renderer() {
        let sample = "\
name of display: :99
display: :99  screen: 0
direct rendering: Yes
Extended renderer info (GLX_MESA_query_renderer):
    Vendor: Intel (0x8086)
OpenGL vendor string: Intel
OpenGL renderer string: Mesa Intel(R) Iris(R) Xe Graphics (ADL GT2)
OpenGL core profile version string: 4.6
";
        assert_eq!(
            parse_glxinfo_renderer(sample).as_deref(),
            Some("Mesa Intel(R) Iris(R) Xe Graphics (ADL GT2)")
        );
        assert_eq!(parse_glxinfo_renderer("no renderer line"), None);
    }

    #[test]
    fn test_ensure_desktop_dir_sets_0700_and_live_socket_detection() {
        let tmp = tempdir().unwrap();
        let desktop_dir = tmp.path().join("desktop");
        ensure_desktop_dir(&desktop_dir).unwrap();
        let mode = fs::metadata(&desktop_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let sock_path = desktop_dir.join("vnc.sock");
        assert!(!is_live_unix_socket(&sock_path));
        let _listener = UnixListener::bind(&sock_path).unwrap();
        assert!(is_live_unix_socket(&sock_path));
    }

    #[test]
    fn test_build_stop_desktop_cmd_avoids_pkill_self_match() {
        let cmd = build_stop_desktop_cmd();
        assert_eq!(cmd[0], "sh");
        assert_eq!(cmd[1], "-c");
        let script = &cmd[2];
        assert!(!script.contains("'Xvnc :99'"));
        assert!(script.contains("pkill -TERM -f '[X]vnc :99' >/dev/null 2>&1 || true"));
        assert!(script.contains("pgrep -f '[X]vnc :99' >/dev/null 2>&1"));
        assert!(script.contains("pkill -KILL -f '[X]vnc :99' >/dev/null 2>&1 || true"));
        assert!(script.contains("pkill -TERM -x xfce4-session >/dev/null 2>&1 || true"));
        assert!(script.contains("pkill -TERM -x vncconfig >/dev/null 2>&1 || true"));
    }

    #[test]
    fn test_install_desktop_blocked_in_hardened_mode() {
        let tmp = tempdir().unwrap();
        let paths = Paths::from_roots(tmp.path(), tmp.path());
        let mut cfg = Config {
            mode: crate::security::OperatingMode::Hardened,
            ..Default::default()
        };
        let err = install_desktop(&paths, &mut cfg).unwrap_err();
        assert!(err.to_string().contains("Hardened mode"));
        assert!(!cfg.desktop.enabled);
    }
}
