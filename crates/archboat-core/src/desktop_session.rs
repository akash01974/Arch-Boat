use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{Config, PackagesManifest, Paths};
use crate::docker::{
    assert_managed_labels, check_free_disk_gate, current_uid_gid, docker_root_dir, inspect_container, DockerCli, ResourceKind,
};
use crate::lifecycle::{start, StartOptions};
use crate::logs::append_log;
use crate::packages::{build_pacman_install_args, EST_PACKAGE_OP_BYTES};
#[cfg(test)]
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

/// Common packages for X11 (Xvnc) desktop presets.
pub const DESKTOP_X11_BASE_PACKAGES: &[&str] = &[
    "tigervnc",
    "xorg-xrandr",
    "xterm",
    "noto-fonts",
    "xclip",
    "socat",
    "dbus",
];

/// Common packages for Wayland (wayvnc) desktop presets.
pub const DESKTOP_WAYLAND_BASE_PACKAGES: &[&str] = &[
    "wayvnc",
    "xorg-xwayland",
    "noto-fonts",
    "socat",
    "dbus",
    "mesa",
];

pub const DESKTOP_WM_XFCE4: &str = "xfce4";
pub const DESKTOP_WM_I3: &str = "i3";
pub const DESKTOP_WM_BSPWM: &str = "bspwm";
pub const DESKTOP_WM_OPENBOX: &str = "openbox";
pub const DESKTOP_WM_AWESOME: &str = "awesome";
pub const DESKTOP_WM_FLUXBOX: &str = "fluxbox";
pub const DESKTOP_WM_SWAY: &str = "sway";
pub const DESKTOP_WM_HYPRLAND: &str = "hyprland";
pub const DESKTOP_WM_CUSTOM: &str = "custom";

pub fn normalize_desktop_wm(wm: &str) -> String {
    let wm = wm.trim().to_ascii_lowercase();
    if wm.is_empty() {
        DESKTOP_WM_XFCE4.to_string()
    } else {
        wm
    }
}

pub fn is_wayland_wm(wm: &str) -> bool {
    matches!(
        normalize_desktop_wm(wm).as_str(),
        DESKTOP_WM_SWAY | DESKTOP_WM_HYPRLAND
    )
}

pub fn desktop_backend_name_for_wm(wm: &str) -> String {
    match normalize_desktop_wm(wm).as_str() {
        DESKTOP_WM_XFCE4 => "TigerVNC Xvnc + XFCE4".to_string(),
        DESKTOP_WM_I3 => "TigerVNC Xvnc + i3".to_string(),
        DESKTOP_WM_BSPWM => "TigerVNC Xvnc + bspwm".to_string(),
        DESKTOP_WM_OPENBOX => "TigerVNC Xvnc + Openbox".to_string(),
        DESKTOP_WM_AWESOME => "TigerVNC Xvnc + Awesome".to_string(),
        DESKTOP_WM_FLUXBOX => "TigerVNC Xvnc + Fluxbox".to_string(),
        DESKTOP_WM_SWAY => "wayvnc (unix socket) + Sway headless".to_string(),
        DESKTOP_WM_HYPRLAND => "wayvnc (unix socket) + Hyprland headless".to_string(),
        DESKTOP_WM_CUSTOM => "Custom desktop session".to_string(),
        other => format!("Custom desktop session ({other})"),
    }
}

fn push_unique(pkgs: &mut Vec<String>, vals: &[&str]) {
    for v in vals {
        if !pkgs.iter().any(|p| p == v) {
            pkgs.push((*v).to_string());
        }
    }
}

pub fn desktop_packages_for_config(cfg: &Config) -> Vec<String> {
    let wm = desktop_wm(cfg);
    let mut pkgs: Vec<String> = Vec::new();
    match wm.as_str() {
        DESKTOP_WM_XFCE4 => push_unique(&mut pkgs, DESKTOP_XFCE_PACKAGES),
        DESKTOP_WM_I3 => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
            push_unique(&mut pkgs, &["i3-wm", "i3status", "dmenu"]);
        }
        DESKTOP_WM_BSPWM => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
            push_unique(&mut pkgs, &["bspwm", "sxhkd", "xdo"]);
        }
        DESKTOP_WM_OPENBOX => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
            push_unique(&mut pkgs, &["openbox"]);
        }
        DESKTOP_WM_AWESOME => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
            push_unique(&mut pkgs, &["awesome"]);
        }
        DESKTOP_WM_FLUXBOX => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
            push_unique(&mut pkgs, &["fluxbox"]);
        }
        DESKTOP_WM_SWAY => {
            push_unique(&mut pkgs, DESKTOP_WAYLAND_BASE_PACKAGES);
            push_unique(&mut pkgs, &["sway", "foot"]);
        }
        DESKTOP_WM_HYPRLAND => {
            push_unique(&mut pkgs, DESKTOP_WAYLAND_BASE_PACKAGES);
            push_unique(&mut pkgs, &["hyprland", "kwin", "foot", "kitty"]);
        }
        DESKTOP_WM_CUSTOM => {
            // Custom can be X11 or Wayland; include both socket tools so user command can choose.
            push_unique(
                &mut pkgs,
                &[
                    "xorg-xrandr",
                    "xterm",
                    "noto-fonts",
                    "xclip",
                    "socat",
                    "dbus",
                ],
            );
            push_unique(&mut pkgs, &["tigervnc", "wayvnc", "xorg-xwayland", "mesa"]);
        }
        _ => {
            push_unique(&mut pkgs, DESKTOP_X11_BASE_PACKAGES);
        }
    }
    if wm == "xfce4" {
        push_unique(&mut pkgs, &["xorg-xprop", "xorg-xwininfo"]);
    } else if is_wayland_wm(&wm) {
        push_unique(&mut pkgs, &["swaybg"]);
    } else if wm != DESKTOP_WM_CUSTOM {
        push_unique(&mut pkgs, &["feh"]);
    }
    if wm != "custom" {
        return pkgs;
    }
    for p in desktop_custom_packages(cfg) {
        if !pkgs.iter().any(|x| x == &p) {
            pkgs.push(p);
        }
    }
    pkgs
}

pub fn desktop_wm(cfg: &Config) -> String {
    let wm = cfg.desktop.wm.trim();
    normalize_desktop_wm(wm)
}

pub fn desktop_custom_packages(cfg: &Config) -> Vec<String> {
    cfg.desktop
        .custom_packages
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub fn desktop_custom_command(cfg: &Config) -> Vec<String> {
    cfg.desktop.custom_command.clone()
}

/// Desktop selection and independently measured live session health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopStatus {
    pub installed: bool,
    pub manifest_current: bool,
    pub running: bool,
    pub healthy: bool,
    pub health_issue: Option<String>,
    pub active_wm: Option<String>,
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
        "-rfbport".into(),
        "-1".into(),
        "-FrameRate=60".into(),
        "-AcceptSetDesktopSize=0".into(),
        "-geometry".to_string(),
        format!("{width}x{height}"),
        "-localhost".to_string(),
    ]
}

fn push_env_common(cmd: &mut Vec<String>) {
    cmd.push("env".to_string());
    cmd.push("-u".to_string());
    cmd.push("WAYLAND_DISPLAY".to_string());
    cmd.push("GDK_BACKEND=x11".to_string());
    cmd.push("QT_QPA_PLATFORM=xcb".to_string());
    cmd.push("SDL_VIDEODRIVER=x11".to_string());
}

/// Keep XFCE and its session bus on the default renderer. The recovery
/// helper inherits that same bus when restoring a missing window manager.
pub fn build_xfce_launch_cmd() -> Vec<String> {
    let mut cmd = Vec::new();
    push_env_common(&mut cmd);
    cmd.extend(["dbus-run-session", "sh", "-ec", include_str!("xfce-session.sh")].map(String::from));
    cmd
}

/// Build an X11 WM launch command for the given preset. Runs under dbus-run-session.
pub fn build_x11_wm_launch_cmd(wm: &str) -> Vec<String> {
    let mut cmd = Vec::new();
    push_env_common(&mut cmd);
    cmd.push("dbus-run-session".to_string());
    match normalize_desktop_wm(wm).as_str() {
        DESKTOP_WM_I3 => cmd.push("i3".to_string()),
        DESKTOP_WM_BSPWM => cmd.extend(["sh".into(), "-c".into(), "sxhkd & exec bspwm".into()]),
        DESKTOP_WM_OPENBOX => cmd.push("openbox-session".to_string()),
        DESKTOP_WM_AWESOME => cmd.push("awesome".to_string()),
        DESKTOP_WM_FLUXBOX => cmd.push("startfluxbox".to_string()),
        _ => cmd.push("sh".to_string()),
    }
    cmd
}

/// Build a headless Wayland compositor command. Runs under its own environment;
/// caller must not inherit the host WAYLAND_DISPLAY.
pub fn build_wayland_wm_launch_cmd(
    wm: &str,
    width: u32,
    height: u32,
) -> Vec<String> {
    let wm = normalize_desktop_wm(wm);
    let mut cmd: Vec<String> = vec![
        "env".to_string(),
        "-u".to_string(),
        "DISPLAY".to_string(),
        "-u".to_string(),
        "WAYLAND_DISPLAY".to_string(),
        "XDG_SESSION_TYPE=wayland".to_string(),
        "WLR_BACKENDS=headless".to_string(),
        "WLR_RENDERER=pixman".to_string(),
        "WLR_LIBINPUT_NO_DEVICES=1".to_string(),
    ];
    cmd.push("dbus-run-session".to_string());
    match wm.as_str() {
        DESKTOP_WM_SWAY => {
            // Arch ships sway with cap_sys_nice, outside the Docker bounding set.
            // Execute a private, unprivileged copy without granting new capabilities.
            cmd.extend([
                "sh".into(),
                "-ec".into(),
                r#"
                install -d -m700 "$HOME/.cache/archboat"
                bin=$(mktemp -d "$HOME/.cache/archboat/sway.XXXXXX")
                install -m700 /usr/bin/sway "$bin/sway"
                "$bin/sway" &
                pid=$!
                trap 'kill "$pid" 2>/dev/null || true' TERM INT
                wait "$pid" || true
                rm -f "$bin/sway"
                rmdir "$bin"
            "#
                .into(),
            ]);
        }
        DESKTOP_WM_HYPRLAND => {
            cmd.extend([
                "sh".into(),
                "-ec".into(),
                include_str!("hyprland-session.sh").into(),
                "archboat".into(),
                width.to_string(),
                height.to_string(),
            ]);
        }
        _ => {
            cmd.push("sh".to_string());
            cmd.push("-c".to_string());
            cmd.push("echo unsupported wayland wm >&2; exit 2".to_string());
        }
    }
    cmd
}

/// Command to discover the compositor Wayland socket name inside the container runtime dir.
/// Prints the socket basename (e.g. wayland-1) or exits nonzero.
pub fn build_find_wayland_socket_cmd() -> Vec<String> {
    let script = concat!(include_str!("desktop-processes.sh"), "\nwayland_socket");
    ["sh", "-ec", script].map(String::from).into()
}

pub fn build_sway_output_cmd(width: u32, height: u32) -> Vec<String> {
    build_sway_output_cmd_with_scale(width, height, 100)
}

pub fn build_sway_output_cmd_with_scale(width: u32, height: u32, scale_percent: u16) -> Vec<String> {
    let scale = crate::config::format_scale_factor(crate::config::normalize_display_scale(scale_percent));
    vec![
        "sh".to_string(),
        "-ec".to_string(),
        r#"pid=$(pgrep --env WLR_BACKENDS=headless -x sway)
        exec timeout 3 swaymsg -s "$XDG_RUNTIME_DIR/sway-ipc.$(id -u).$pid.sock" "$@""#.into(),
        "archboat".into(),
        "output".to_string(),
        "HEADLESS-1".to_string(),
        "resolution".to_string(),
        format!("{width}x{height}"),
        "scale".to_string(),
        scale,
    ]
}

pub fn build_hyprland_monitor_cmd(width: u32, height: u32) -> Vec<String> {
    build_hyprland_monitor_cmd_with_scale(width, height, 100)
}

pub fn build_hyprland_monitor_cmd_with_scale(width: u32, height: u32, scale_percent: u16) -> Vec<String> {
    let scale = crate::config::format_scale_factor(crate::config::normalize_display_scale(scale_percent));
    vec![
        "sh".into(),
        "-c".into(),
        include_str!("hyprland-output.sh").into(),
        "archboat".into(),
        format!("{width}x{height}"),
        scale,
    ]
}

/// The guest helper restores its own compositor setting as soon as stdin closes.
pub struct LocalCursor(std::process::Child);

impl Drop for LocalCursor {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.0.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Xvnc and Sway already negotiate rich RFB cursors. A headless Hyprland
/// instead draws into the video, so only use a local arrow after confirmation.
pub fn enable_local_cursor(cfg: &Config) -> Option<LocalCursor> {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let (uid, gid) = current_uid_gid();
    let cmd = ["sh", "-ec", include_str!("hyprland-cursor.sh")].map(String::from);
    let mut args = build_wayland_exec_args(&cfg.container_name, uid, gid, false, None, &cmd);
    args.insert(1, "-i".into());
    let (mut response, output) = UnixStream::pair().ok()?;
    response.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let child = Command::new("docker")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(output)))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let guard = LocalCursor(child);
    let mut ready = [0; 6];
    response.read_exact(&mut ready).ok()?;
    (&ready == b"ready\n").then_some(guard)
}

/// Build the wayvnc launch command (Arch wayvnc): `wayvnc unix:<socket-path>`.
/// WAYLAND_DISPLAY must be set in the environment by the caller.
pub fn build_wayvnc_launch_cmd() -> Vec<String> {
    let script = format!(
        "umask 077; rm -f {sock}; exec wayvnc --max-fps=60 --disable-resizing --output=HEADLESS-1 unix:{sock}",
        sock = CONTAINER_VNC_SOCKET
    );
    vec!["sh".to_string(), "-c".to_string(), script]
}

/// Build a custom desktop launch command. Uses cfg.desktop.custom_command; if empty returns error.
pub fn build_custom_launch_cmd(cfg: &Config) -> Result<Vec<String>> {
    let cmd = desktop_custom_command(cfg);
    if cmd.first().is_none_or(|arg| arg.trim().is_empty() || arg.starts_with('-'))
        || cmd.iter().any(|arg| arg.contains('\0')) {
        return Err(ArchBoatError::Environment(
            "Enter the custom desktop executable followed by its arguments.".to_string(),
        ));
    }
    Ok(cmd)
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

/// Build `docker exec` args for headless Wayland sessions (no host DISPLAY/WAYLAND_DISPLAY).
pub fn build_wayland_exec_args(
    container_name: &str,
    uid: u32,
    gid: u32,
    detached: bool,
    wayland_display: Option<&str>,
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
    args.push("-e".to_string());
    args.push("XDG_SESSION_TYPE=wayland".to_string());
    if let Some(name) = wayland_display {
        args.push("-e".to_string());
        args.push(format!("WAYLAND_DISPLAY={name}"));
    } else {
        // Ensure we never leak host WAYLAND_DISPLAY into compositor startup.
        args.push("-e".to_string());
        args.push("WAYLAND_DISPLAY=".to_string());
    }
    // No DISPLAY; XWayland can be used by apps later but compositor starts headless.
    args.push("-e".to_string());
    args.push("DISPLAY=".to_string());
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
    let output =
        Command::new("docker")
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

fn is_container_socket(container_name: &str, uid: u32, gid: u32, path: &str) -> Result<bool> {
    let cmd = vec!["test".to_string(), "-S".to_string(), path.to_string()];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

pub fn validate_desktop_selection(cfg: &Config) -> Result<()> {
    let wm = desktop_wm(cfg);
    match wm.as_str() {
        "xfce4" | "i3" | "bspwm" | "openbox" | "awesome" | "fluxbox" | "sway" | "hyprland" => {}
        "custom" => {
            build_custom_launch_cmd(cfg)?;
            for pkg in &cfg.desktop.custom_packages {
                crate::packages::validate_pkg_name(pkg)?;
            }
        }
        _ => return Err(ArchBoatError::Environment(format!("Unsupported desktop window manager '{wm}'."))),
    }
    if cfg.desktop.render_node && wm != DESKTOP_WM_HYPRLAND {
        return Err(ArchBoatError::Environment("Only Hyprland supports the render-node option.".into()));
    }
    validate_resolution(&cfg.desktop.resolution)?;
    Ok(())
}

pub fn check_desktop_switch(old: &Config, cfg: &Config) -> Result<()> {
    validate_desktop_selection(cfg)?;
    let switched = desktop_wm(old) != desktop_wm(cfg)
        || old.desktop.render_node != cfg.desktop.render_node
        || old.desktop.custom_command != cfg.desktop.custom_command
        || old.desktop.custom_packages != cfg.desktop.custom_packages;
    if switched && managed_guest_running(old)? {
        let probe = probe_guest(old, false)?;
        if field(&probe, "server").is_some() || field(&probe, "wm").is_some() {
            return Err(ArchBoatError::Environment(
                "Stop the active desktop before switching window managers or device access.".into(),
            ));
        }
    }
    Ok(())
}

fn save_desktop_packages(paths: &Paths, cfg: &Config) -> Result<()> {
    PackagesManifest { pacman: desktop_packages_for_config(cfg), aur: Vec::new() }
        .save(&paths.desktop_packages_file)
}

fn install_selected_packages(paths: &Paths, cfg: &Config) -> Result<()> {
    validate_desktop_selection(cfg)?;
    let pkgs = desktop_packages_for_config(cfg);
    let pacman_args = build_pacman_install_args(&pkgs)?;
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;
    crate::packages::ensure_pacman_unlocked(&cfg.container_name)?;
    let mut exec_args = vec!["exec".to_string(), cfg.container_name.clone()];
    exec_args.extend(pacman_args);
    let code = DockerCli::run_inherit(&exec_args)?;
    if code != 0 {
        return Err(ArchBoatError::PackageCommand {
            command: exec_args.join(" "),
            message: format!("exited with status {code}"),
        });
    }
    save_desktop_packages(paths, cfg)?;
    let _ = append_log(&paths.logs_dir, "INFO", &format!(
        "Installed {} desktop packages for {}", pkgs.len(), desktop_wm(cfg)
    ));
    Ok(())
}

pub fn install_desktop(paths: &Paths, cfg: &mut Config) -> Result<()> {
    install_desktop_with_options(paths, cfg, &StartOptions::default())
}

pub fn install_desktop_with_options(paths: &Paths, cfg: &mut Config, opts: &StartOptions) -> Result<()> {
    crate::packages::ensure_packages_mutable(cfg)?;
    validate_desktop_selection(cfg)?;
    start(paths, cfg, opts)?;
    ensure_desktop_dir(&paths.desktop_dir)?;
    install_selected_packages(paths, cfg)?;
    cfg.desktop.enabled = true;
    cfg.save(&paths.config_file)
}

/// Disable desktop mode without removing applications or user settings.
pub fn uninstall_desktop(paths: &Paths, cfg: &mut Config) -> Result<()> {
    stop_desktop(cfg)?;
    if paths.desktop_packages_file.exists() {
        fs::remove_file(&paths.desktop_packages_file).map_err(|source| ArchBoatError::Io {
            path: paths.desktop_packages_file.clone(),
            source,
        })?;
    }
    cfg.desktop.enabled = false;
    cfg.desktop.render_node = false;
    cfg.save(&paths.config_file)?;
    let _ = append_log(&paths.logs_dir, "INFO", "Disabled desktop mode");
    Ok(())
}

/// A restored snapshot can contain a previous WM. Derive the required packages
/// from the current selection and only update the manifest after verification.
pub fn restore_desktop_packages(paths: &Paths, cfg: &Config) -> Result<()> {
    if !cfg.desktop.enabled || cfg.mode == crate::security::OperatingMode::Hardened {
        return Ok(());
    }
    validate_desktop_selection(cfg)?;
    if selected_packages_installed(cfg)? {
        return save_desktop_packages(paths, cfg);
    }
    install_selected_packages(paths, cfg)
}

fn selected_packages_installed(cfg: &Config) -> Result<bool> {
    let (uid, gid) = current_uid_gid();
    let mut cmd = vec!["pacman".into(), "-T".into(), "--".into()];
    cmd.extend(desktop_packages_for_config(cfg));
    let (code, out) = docker_exec_dev_status(&cfg.container_name, uid, gid, false, &cmd)?;
    match code {
        0 => Ok(true),
        127 if !out.trim().is_empty() => Ok(false),
        _ => Err(ArchBoatError::Environment(format!("Could not check desktop packages (pacman -T exited with {code})."))),
    }
}

fn wait_for_container_socket(
    container_name: &str,
    uid: u32,
    gid: u32,
    path: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if is_container_socket(container_name, uid, gid, path)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(ArchBoatError::Environment(format!(
                "Timed out waiting for socket '{path}'"
            )));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_wayland_socket(
    container_name: &str,
    uid: u32,
    gid: u32,
    timeout: Duration,
) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let find_cmd = build_find_wayland_socket_cmd();
    loop {
        let args = build_wayland_exec_args(container_name, uid, gid, false, None, &find_cmd);
        if let Ok(out) = DockerCli::run_capture(&args) {
            let name = out.trim().lines().last().unwrap_or("").trim().to_string();
            if !name.is_empty() && name.starts_with("wayland-") && !name.ends_with(".lock") {
                return Ok(name);
            }
        }
        if Instant::now() >= deadline {
            return Err(ArchBoatError::Environment(
                "Timed out waiting for headless Wayland compositor socket in /tmp/runtime"
                    .to_string(),
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn start_desktop(paths: &Paths, cfg: &Config) -> Result<()> {
    start_desktop_with_options(paths, cfg, &StartOptions::default(), false)
}

/// Validate changes and obtain restart consent before closing any live session.
pub fn start_desktop_with_options(paths: &Paths, cfg: &Config, opts: &StartOptions, restart: bool) -> Result<()> {
    validate_desktop_selection(cfg)?;
    let wm = desktop_wm(cfg);
    if !cfg.desktop.enabled {
        return Err(ArchBoatError::Environment("Install the desktop first with 'archboat desktop install'.".into()));
    }
    if wm == DESKTOP_WM_HYPRLAND && cfg.mode == crate::security::OperatingMode::Isolated && !cfg.desktop.render_node {
        return Err(ArchBoatError::Environment("Hyprland needs GPU access. Run 'archboat desktop wm hyprland --render-node' and apply the change, or select Sway for software rendering.".into()));
    }
    let (w, h) = validate_resolution(&cfg.desktop.resolution)?;
    ensure_desktop_dir(&paths.desktop_dir)?;
    let lock = fs::File::open(&paths.desktop_dir).map_err(|source| ArchBoatError::Io {
        path: paths.desktop_dir.clone(), source,
    })?;
    lock.try_lock().map_err(|_| ArchBoatError::Environment("A desktop start is already in progress.".into()))?;
    start(paths, cfg, opts)?;
    let (uid, gid) = current_uid_gid();
    let probe = probe_guest(cfg, false)?;
    let status = status_from_probe(cfg, &paths.desktop_dir.join("vnc.sock"), false, Some(&probe));
    if status.running && !restart {
        if status.active_wm.as_deref() == Some(&wm) && status.healthy {
            return Ok(());
        }
        let reason = status.health_issue.as_deref().unwrap_or("Another desktop is already running.");
        return Err(ArchBoatError::Environment(format!("{reason} Use 'archboat desktop restart' to replace it.")));
    }
    if !selected_packages_installed(cfg)? {
        return Err(ArchBoatError::Environment(format!("Missing packages for {wm}. Run 'archboat desktop install' first.")));
    }
    if !desktop_manifest_current(paths, cfg)? {
        save_desktop_packages(paths, cfg)?;
    }
    if restart && status.running {
        stop_desktop(cfg)?;
    }
    let prepare = ["sh", "-ec", "install -d -m700 /tmp/runtime/desktop"].map(String::from);
    DockerCli::run_capture(&build_desktop_exec_args(&cfg.container_name, uid, gid, false, false, &prepare))?;

    if is_wayland_wm(&wm) {
        start_wayland_desktop(cfg, &wm, uid, gid, w, h)?;
    } else {
        start_x11_desktop(cfg, &wm, uid, gid, w, h)?;
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let probe = probe_guest(cfg, false)?;
        let current = status_from_probe(cfg, &paths.desktop_dir.join("vnc.sock"), false, Some(&probe));
        if current.healthy && current.active_wm.as_deref() == Some(&wm) && current.resolution == format!("{w}x{h}") {
            break;
        }
        if Instant::now() >= deadline {
            let reason = current.health_issue.unwrap_or_else(|| {
                if current.running { format!("Expected {wm} at {w}x{h}, found {} at {}.", current.backend, current.resolution) }
                else { "The desktop processes exited.".into() }
            });
            return Err(ArchBoatError::Environment(format!("{wm} did not become ready. {reason}")));
        }
        thread::sleep(Duration::from_millis(200));
    }
    let _ = append_log(&paths.logs_dir, "INFO", &format!("Started desktop session ({wm}, {w}x{h})"));
    Ok(())
}

const BUNDLED_WALLPAPER: &[u8] = include_bytes!("../../../gui/public/harbor.png");

fn bundled_wallpaper_sha256() -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(BUNDLED_WALLPAPER);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// Stream the bundled image into guest storage without adding a host bind mount.
fn install_wallpaper(name: &str, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    let expected = bundled_wallpaper_sha256();
    let mut child = Command::new("docker")
        .args([
            "exec",
            "-i",
            "--user",
            &format!("{uid}:{gid}"),
            name,
            "sh",
            "-ec",
            r#"dir=/home/dev/.local/share/backgrounds
            mkdir -p "$dir"
            file="$dir/archboat-harbor.png"
            if [ -s "$file" ] && [ "$(sha256sum "$file" | awk '{print $1}')" = "$1" ]; then
                cat >/dev/null
                exit 0
            fi
            tmp=$(mktemp "$dir/.harbor.XXXXXX")
            trap 'rm -f "$tmp"' EXIT
            cat > "$tmp"
            mv -T "$tmp" "$file""#,
            "archboat",
            &expected,
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(BUNDLED_WALLPAPER);
    let status = child.wait()?;
    written?;
    if !status.success() {
        return Err(std::io::Error::other("guest wallpaper installation failed"));
    }
    Ok(())
}

fn apply_wallpaper(cfg: &Config, wm: &str, uid: u32, gid: u32, socket: Option<&str>) {
    if wm == DESKTOP_WM_CUSTOM || install_wallpaper(&cfg.container_name, uid, gid).is_err() {
        return;
    }
    let cmd = vec![
        "sh".into(),
        "-c".into(),
        include_str!("wallpaper.sh").into(),
        "wallpaper".into(),
        wm.into(),
    ];
    let args = if socket.is_some() {
        build_wayland_exec_args(&cfg.container_name, uid, gid, true, socket, &cmd)
    } else {
        build_desktop_exec_args(&cfg.container_name, uid, gid, true, true, &cmd)
    };
    let _ = DockerCli::run_capture(&args);
}

fn x11_launch_command(cfg: &Config, wm: &str) -> Result<Vec<String>> {
    let base = match wm {
        DESKTOP_WM_XFCE4 => build_xfce_launch_cmd(),
        DESKTOP_WM_CUSTOM => {
            let mut cmd = vec!["env".into(), "ARCHBOAT_CUSTOM_DESKTOP=1".into()];
            cmd.extend(build_custom_launch_cmd(cfg)?);
            cmd
        }
        _ => build_x11_wm_launch_cmd(wm),
    };
    let scale_pct = crate::config::normalize_display_scale(cfg.desktop.scale_percent);
    if scale_pct == 100 {
        return Ok(base);
    }
    let factor = crate::config::format_scale_factor(scale_pct);
    let dpi = (96u32 * u32::from(scale_pct) + 50) / 100;
    let mut cmd = vec![
        "env".into(),
        format!("GDK_DPI_SCALE={factor}"),
        format!("QT_SCALE_FACTOR={factor}"),
        format!("ARCHBOAT_XFT_DPI={dpi}"),
    ];
    cmd.extend(base);
    Ok(cmd)
}

fn start_x11_desktop(cfg: &Config, wm: &str, uid: u32, gid: u32, w: u32, h: u32) -> Result<()> {
    let run = |detached, display, cmd: &[String]| {
        DockerCli::run_capture(&build_desktop_exec_args(&cfg.container_name, uid, gid, detached, display, cmd))
    };
    let prepare = concat!(include_str!("desktop-processes.sh"), "\nclear_x99\nrm -f /tmp/runtime/desktop/vnc.sock");
    run(false, false, &["sh", "-ec", prepare].map(String::from))?;
    run(true, false, &build_xvnc_args(w, h))?;
    wait_for_container_socket(&cfg.container_name, uid, gid, CONTAINER_VNC_SOCKET, Duration::from_secs(5))?;

    let clipboard = ["sh", "-c", "if command -v vncconfig >/dev/null; then exec vncconfig -nowin; fi"].map(String::from);
    run(true, true, &clipboard)?;
    run(true, true, &x11_launch_command(cfg, wm)?)?;
    apply_wallpaper(cfg, wm, uid, gid, None);
    Ok(())
}

fn start_wayland_desktop(cfg: &Config, wm: &str, uid: u32, gid: u32, w: u32, h: u32) -> Result<()> {
    let run = |detached, display, cmd: &[String]| {
        DockerCli::run_capture(&build_wayland_exec_args(&cfg.container_name, uid, gid, detached, display, cmd))
    };
    let comp = build_wayland_wm_launch_cmd(wm, w, h);
    run(true, None, &comp)?;
    let display = wait_for_wayland_socket(&cfg.container_name, uid, gid, Duration::from_secs(10))?;
    let output = if wm == DESKTOP_WM_HYPRLAND {
        build_hyprland_monitor_cmd_with_scale(w, h, cfg.desktop.scale_percent)
    } else {
        build_sway_output_cmd_with_scale(w, h, cfg.desktop.scale_percent)
    };
    run(false, Some(&display), &output)?;
    apply_wallpaper(cfg, wm, uid, gid, Some(&display));
    run(true, Some(&display), &build_wayvnc_launch_cmd())?;
    Ok(())
}

pub fn build_stop_desktop_cmd() -> Vec<String> {
    let script = concat!(include_str!("desktop-processes.sh"), "\n", include_str!("desktop-stop.sh"));
    ["sh", "-ec", script].map(String::from).into()
}

pub fn stop_desktop(cfg: &Config) -> Result<()> {
    if !managed_guest_running(cfg)? {
        return Ok(());
    }
    let (uid, gid) = current_uid_gid();
    DockerCli::run_capture(&build_desktop_exec_args(&cfg.container_name, uid, gid, false, false, &build_stop_desktop_cmd()))?;
    Ok(())
}

pub fn restart_desktop(paths: &Paths, cfg: &Config) -> Result<()> {
    start_desktop_with_options(paths, cfg, &StartOptions::default(), true)
}

fn managed_guest_running(cfg: &Config) -> Result<bool> {
    let Some(info) = inspect_container(&cfg.container_name)? else {
        return Ok(false);
    };
    assert_managed_labels(
        ResourceKind::Container, &cfg.container_name, &info.labels,
        Some(&cfg.container_name), false,
    )?;
    Ok(info.running)
}

const PROBE: &str = concat!(include_str!("desktop-processes.sh"), "\n", include_str!("desktop-probe.sh"));

fn probe_guest(cfg: &Config, details: bool) -> Result<String> {
    let (uid, gid) = current_uid_gid();
    let mode = if details { "full" } else { "quick" };
    let mut cmd = vec!["timeout".into(), "8".into(), "sh".into(), "-ec".into(), PROBE.into(), "archboat".into(), mode.into()];
    if details {
        let packages = desktop_packages_for_config(cfg);
        if crate::packages::validate_pkg_names(&packages).is_ok() {
            cmd.extend(packages);
        }
    }
    let args = build_desktop_exec_args(&cfg.container_name, uid, gid, false, true, &cmd);
    DockerCli::run_capture(&args).map_err(|err| match err {
        ArchBoatError::DockerCommand { message, .. } => {
            let reason = if message.is_empty() { "guest probe failed or timed out" } else { message.trim() };
            ArchBoatError::Environment(format!("Unable to inspect desktop in '{}': {reason}", cfg.container_name))
        }
        other => other,
    })
}

fn field<'a>(probe: &'a str, key: &str) -> Option<&'a str> {
    probe.lines().filter_map(|line| line.split_once('='))
        .find_map(|(k, v)| (k == key && !v.is_empty()).then_some(v))
}

fn status_from_probe(cfg: &Config, host: &Path, manifest_current: bool, probe: Option<&str>) -> DesktopStatus {
    let configured = desktop_wm(cfg);
    let get = |name| field(probe.unwrap_or_default(), name);
    let active_wm = get("wm");
    let server = get("server");
    let running = active_wm.is_some() || server.is_some();
    // The socket lives on a bind mount. Match both device and inode to the
    // guest listener, without connecting or following a guest-created symlink.
    let socket_id = get("socket").filter(|_| server.is_some());
    let host_socket_path = socket_id.and_then(|id| {
        let meta = fs::symlink_metadata(host).ok()?;
        (meta.file_type().is_socket() && id == format!("{}:{}", meta.dev(), meta.ino()))
            .then(|| host.to_path_buf())
    });
    let socket_ready = socket_id.is_some() && (host_socket_path.is_some() || get("socat").is_some());
    let issue = if !running {
        None
    } else if server.is_none() {
        Some("The desktop has no running VNC server.")
    } else if !socket_ready {
        Some("The private VNC socket is unavailable. Restart the desktop.")
    } else if active_wm.is_none() {
        Some("The VNC server is running without a window manager.")
    } else if let Some(issue) = get("issue") {
        Some(issue)
    } else if get("resolution").is_none() {
        Some("The desktop output is not ready.")
    } else {
        None
    };
    let backend = match (active_wm, server) {
        (None, Some("xvnc")) => "TigerVNC Xvnc".into(),
        (None, Some("wayvnc")) => "WayVNC".into(),
        _ => desktop_backend_name_for_wm(active_wm.unwrap_or(&configured)),
    };
    DesktopStatus {
        installed: cfg.desktop.enabled && if probe.is_some() { get("packages").is_some() } else { manifest_current },
        manifest_current,
        running,
        healthy: running && issue.is_none(),
        health_issue: issue.map(str::to_owned),
        active_wm: active_wm.map(str::to_owned),
        socket_ready,
        host_socket_path,
        resolution: get("resolution").unwrap_or(&cfg.desktop.resolution).to_owned(),
        backend,
        gpu_renderer: get("renderer").map(str::to_owned),
        audio_ready: get("audio").is_some(),
    }
}

fn desktop_manifest_current(paths: &Paths, cfg: &Config) -> Result<bool> {
    let manifest = PackagesManifest::load_or_default(&paths.desktop_packages_file)?;
    let required = desktop_packages_for_config(cfg);
    Ok(manifest.pacman.len() == required.len() && required.iter().all(|p| manifest.pacman.contains(p)))
}

/// Inspect the active desktop independently of the user's next WM selection.
pub fn desktop_status(paths: &Paths, cfg: &Config) -> Result<DesktopStatus> {
    let manifest_current = desktop_manifest_current(paths, cfg)?;
    let probe = managed_guest_running(cfg)?.then(|| probe_guest(cfg, true)).transpose()?;
    Ok(status_from_probe(cfg, &paths.desktop_dir.join("vnc.sock"), manifest_current, probe.as_deref()))
}

/// Check only the running session, without package queries or launching glxinfo.
pub fn desktop_runtime(paths: &Paths, cfg: &Config) -> Result<DesktopStatus> {
    let probe = managed_guest_running(cfg)?.then(|| probe_guest(cfg, false)).transpose()?;
    Ok(status_from_probe(cfg, &paths.desktop_dir.join("vnc.sock"), false, probe.as_deref()))
}

/// Explicit resizing is the only way a viewer changes the guest output.
pub fn set_desktop_resolution(paths: &Paths, cfg: &mut Config, res: &str) -> Result<()> {
    let (w, h) = validate_resolution(res)?;
    let normalized = format!("{w}x{h}");
    let status = desktop_runtime(paths, cfg)?;
    if status.running {
        let wm = status.active_wm.as_deref().ok_or_else(|| ArchBoatError::Environment(
            "No active window manager. Restart the desktop before resizing.".into()
        ))?;
        let (uid, gid) = current_uid_gid();
        let args = if is_wayland_wm(wm) {
            let display = wait_for_wayland_socket(&cfg.container_name, uid, gid, Duration::from_secs(2))?;
            let cmd = if wm == DESKTOP_WM_HYPRLAND {
                build_hyprland_monitor_cmd_with_scale(w, h, cfg.desktop.scale_percent)
            } else {
                build_sway_output_cmd_with_scale(w, h, cfg.desktop.scale_percent)
            };
            build_wayland_exec_args(&cfg.container_name, uid, gid, false, Some(&display), &cmd)
        } else {
            build_desktop_exec_args(&cfg.container_name, uid, gid, false, true, &build_xrandr_resize_cmd(w, h))
        };
        DockerCli::run_capture(&args)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while field(&probe_guest(cfg, false)?, "resolution") != Some(normalized.as_str()) {
            if Instant::now() >= deadline {
                return Err(ArchBoatError::Environment(format!("The desktop could not apply {normalized}.")));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    cfg.desktop.resolution = normalized.clone();
    cfg.save(&paths.config_file)?;
    let _ = append_log(&paths.logs_dir, "INFO", &format!("Updated desktop resolution to {normalized}"));
    Ok(())
}

/// Update virtual desktop display scaling (100..=250%). Applies live on running
/// Wayland compositors (Hyprland/Sway); X11 sessions pick it up on next restart.
pub fn set_desktop_scale(paths: &Paths, cfg: &mut Config, scale_percent: u16) -> Result<u16> {
    let normalized = crate::config::normalize_display_scale(scale_percent);
    let status = desktop_runtime(paths, cfg)?;
    if status.running {
        if let Some(wm) = status.active_wm.as_deref().filter(|w| is_wayland_wm(w)) {
            let res = if !status.resolution.is_empty() {
                status.resolution.as_str()
            } else {
                cfg.desktop.resolution.as_str()
            };
            if let Ok((w, h)) = validate_resolution(res) {
                let (uid, gid) = current_uid_gid();
                let display = wait_for_wayland_socket(&cfg.container_name, uid, gid, Duration::from_secs(2))?;
                let cmd = if wm == DESKTOP_WM_HYPRLAND {
                    build_hyprland_monitor_cmd_with_scale(w, h, normalized)
                } else {
                    build_sway_output_cmd_with_scale(w, h, normalized)
                };
                let args = build_wayland_exec_args(&cfg.container_name, uid, gid, false, Some(&display), &cmd);
                DockerCli::run_capture(&args)?;
            }
        }
    }
    cfg.desktop.scale_percent = normalized;
    cfg.save(&paths.config_file)?;
    let _ = append_log(&paths.logs_dir, "INFO", &format!("Updated desktop display scaling to {normalized}%"));
    Ok(normalized)
}

/// PRIME is an application preference. Applying it to dbus-run-session would
/// force the entire desktop (including GTK and the window manager) onto NVIDIA.
fn desktop_app_command(cfg: &Config, command: &[String], prime: Option<bool>) -> Result<Vec<String>> {
    if command.first().is_none_or(|s| s.is_empty() || s.starts_with('-')) {
        return Err(ArchBoatError::Environment("Expected an executable and its arguments.".into()));
    }
    let mut cmd = Vec::new();
    let app_scale = crate::config::normalize_app_scale(cfg.app_scale_percent);
    if app_scale != 100 {
        let factor = crate::config::format_scale_factor(app_scale);
        cmd.extend([
            "env".into(),
            format!("GDK_DPI_SCALE={factor}"),
            format!("QT_SCALE_FACTOR={factor}"),
            format!("ELM_SCALE={factor}"),
        ]);
    }
    if prime.unwrap_or(cfg.desktop.use_prime) {
        if cfg.mode == crate::security::OperatingMode::Isolated
            || (cfg.mode.is_sandbox() && !cfg.sandbox.allow_gpu)
        {
            return Err(ArchBoatError::Environment("NVIDIA PRIME is unavailable in this mode. Disable app PRIME or pass --no-prime.".into()));
        }
        cmd.push("/usr/local/bin/prime".into());
    }
    cmd.extend_from_slice(command);
    Ok(cmd)
}

/// Launch in the running private session, without exporting the host display.
/// The GUI requests a preset terminal by omitting the command.
pub fn exec_desktop_app(cfg: &Config, command: Option<&[String]>, prime: Option<bool>, detached: bool) -> Result<i32> {
    if !managed_guest_running(cfg)? {
        return Err(ArchBoatError::Environment("Start the desktop first.".into()));
    }
    let probe = probe_guest(cfg, false)?;
    let wm = field(&probe, "wm").filter(|_| field(&probe, "resolution").is_some())
        .ok_or_else(|| ArchBoatError::Environment("No active desktop output. Start or restart the desktop.".into()))?;
    let terminal = match wm {
        "xfce4" => vec!["xfce4-terminal".into(), "--disable-server".into()],
        "sway" | "hyprland" => vec!["foot".into()],
        _ => vec!["xterm".into()],
    };
    let cmd = desktop_app_command(cfg, command.unwrap_or(&terminal), prime)?;
    let (uid, gid) = current_uid_gid();
    let args = if is_wayland_wm(wm) {
        let display = field(&probe, "display").ok_or_else(|| ArchBoatError::Environment("No private Wayland socket.".into()))?;
        build_wayland_exec_args(&cfg.container_name, uid, gid, detached, Some(display), &cmd)
    } else {
        build_desktop_exec_args(&cfg.container_name, uid, gid, detached, true, &cmd)
    };
    DockerCli::run_inherit(&args)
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
                "-rfbport",
                "-1",
                "-FrameRate=60",
                "-AcceptSetDesktopSize=0",
                "-geometry",
                "1920x1080",
                "-localhost",
            ]
        );

        let mut cfg = Config::default();
        cfg.desktop.use_prime = true;
        let xfce = x11_launch_command(&cfg, "xfce4").unwrap();
        assert!(xfce.iter().any(|s| s == "GDK_BACKEND=x11"));
        assert!(xfce.iter().any(|s| s == "dbus-run-session"));
        assert!(xfce.last().unwrap().contains("exec startxfce4"));
        for launch in [xfce, x11_launch_command(&cfg, "i3").unwrap(), build_wayland_wm_launch_cmd("hyprland", 1280, 800)] {
            assert!(!launch.iter().any(|s| s.contains("/prime")));
        }
        let app = vec!["glxinfo".into(), "-B".into()];
        assert_eq!(desktop_app_command(&cfg, &app, None).unwrap(), ["/usr/local/bin/prime", "glxinfo", "-B"]);
        assert_eq!(desktop_app_command(&cfg, &app, Some(false)).unwrap(), app);
        cfg.mode = crate::security::OperatingMode::Isolated;
        assert!(desktop_app_command(&cfg, &app, None).is_err());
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
    fn stop_targets_private_sessions_and_protects_legacy_mounts() {
        let script = build_stop_desktop_cmd().join(" ");
        assert!(script.contains("--env DISPLAY=:99"));
        assert!(script.contains("/proc/self/mountinfo"));
        assert!(!script.contains("pkill -TERM -x"));
    }

    #[test]
    fn custom_commands_preserve_literal_argv_and_reject_unsafe_executables() {
        let mut cfg = Config::default();
        cfg.desktop.wm = "custom".into();
        cfg.desktop.custom_command = vec!["prog".into(), "".into(), " hello ".into()];
        assert_eq!(build_custom_launch_cmd(&cfg).unwrap(), cfg.desktop.custom_command);
        cfg.desktop.custom_command = vec!["--bad".into()];
        assert!(build_custom_launch_cmd(&cfg).is_err());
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

    #[test]
    fn test_wm_preset_packages_and_backend() {
        let mut cfg = Config::default();
        cfg.desktop.wm = "i3".into();
        let pkgs = desktop_packages_for_config(&cfg);
        assert!(pkgs.contains(&"tigervnc".to_string()));
        assert!(pkgs.contains(&"i3-wm".to_string()));
        assert!(pkgs.contains(&"feh".to_string()));
        assert_eq!(desktop_backend_name_for_wm("i3"), "TigerVNC Xvnc + i3");

        cfg.desktop.wm = "openbox".into();
        let pkgs = desktop_packages_for_config(&cfg);
        assert!(pkgs.contains(&"openbox".to_string()));
        assert!(!pkgs.iter().any(|p| p == "obconf"));

        cfg.desktop.wm = "sway".into();
        let pkgs = desktop_packages_for_config(&cfg);
        assert!(pkgs.contains(&"wayvnc".to_string()));
        assert!(pkgs.contains(&"sway".to_string()));
        assert!(pkgs.contains(&"swaybg".to_string()));
        assert!(is_wayland_wm(&cfg.desktop.wm));

        cfg.desktop.wm = "hyprland".into();
        let pkgs = desktop_packages_for_config(&cfg);
        assert!(pkgs.contains(&"hyprland".to_string()));
        assert!(is_wayland_wm("hyprland"));
    }

    #[test]
    fn test_custom_packages_and_command() {
        let mut cfg = Config::default();
        cfg.desktop.wm = "custom".into();
        cfg.desktop.custom_packages = vec!["htop".into(), "i3-wm".into()];
        cfg.desktop.custom_command = vec!["dbus-run-session".into(), "i3".into()];
        let pkgs = desktop_packages_for_config(&cfg);
        assert!(pkgs.contains(&"htop".to_string()));
        assert!(pkgs.contains(&"i3-wm".to_string()));
        assert!(!pkgs.contains(&"feh".to_string()));
        let cmd = build_custom_launch_cmd(&cfg).unwrap();
        assert_eq!(cmd, vec!["dbus-run-session", "i3"]);
    }

    #[test]
    fn hyprland_uses_headless_output_for_start_and_resize() {
        let cmd = build_hyprland_monitor_cmd(1920, 1080);
        assert_eq!(&cmd[cmd.len() - 2..], ["1920x1080", "1"]);
        assert!(cmd[2].contains("output create headless"));
        assert!(cmd[2].contains("WAYLAND-1',disabled=true"));

        let scaled = build_hyprland_monitor_cmd_with_scale(2560, 1440, 150);
        assert_eq!(&scaled[scaled.len() - 2..], ["2560x1440", "1.5"]);

        let sway = build_sway_output_cmd_with_scale(1920, 1080, 125);
        assert_eq!(&sway[sway.len() - 4..], ["resolution", "1920x1080", "scale", "1.25"]);
    }

    #[test]
    fn x11_and_desktop_app_scaling_injects_expected_env_vars() {
        let mut cfg = Config::default();
        cfg.desktop.scale_percent = 125;
        cfg.app_scale_percent = 150;
        let x11 = x11_launch_command(&cfg, DESKTOP_WM_XFCE4).unwrap();
        let joined_x11 = x11.join(" ");
        assert!(joined_x11.contains("GDK_DPI_SCALE=1.25"));
        assert!(joined_x11.contains("QT_SCALE_FACTOR=1.25"));
        assert!(joined_x11.contains("ARCHBOAT_XFT_DPI=120"));

        let app = desktop_app_command(&cfg, &["foot".into()], Some(false)).unwrap();
        let joined_app = app.join(" ");
        assert!(joined_app.contains("GDK_DPI_SCALE=1.5"));
        assert!(joined_app.contains("QT_SCALE_FACTOR=1.5"));
        assert!(joined_app.contains("ELM_SCALE=1.5"));
    }

    #[test]
    fn test_wayvnc_command_is_arch_unix_socket_form() {
        let cmd = build_wayvnc_launch_cmd();
        assert_eq!(cmd[0], "sh");
        assert!(cmd[2].contains("exec wayvnc --max-fps=60 --disable-resizing --output=HEADLESS-1 unix:/tmp/runtime/desktop/vnc.sock"));
        assert!(!cmd[2].contains("--socket"));
        assert!(!cmd[2].contains("--unix-socket"));
        assert!(!cmd[2].contains("5900"));
    }

    #[test]
    fn test_wayland_exec_args_unset_display_and_set_wayland_display() {
        let cmd = vec![
            "wayvnc".to_string(),
            "unix:/tmp/runtime/desktop/vnc.sock".to_string(),
        ];
        let args = build_wayland_exec_args("archboat", 1000, 1000, true, Some("wayland-1"), &cmd);
        assert!(args
            .windows(2)
            .any(|w| w == ["-e", "WAYLAND_DISPLAY=wayland-1"]));
        assert!(args.windows(2).any(|w| w == ["-e", "DISPLAY="]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-e", "XDG_SESSION_TYPE=wayland"]));
    }
    #[test]
    fn active_viewer_survives_selection_and_manifest_drift() {
        let dir = tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.desktop.enabled = true;
        let host = dir.path().join("vnc.sock");
        let _server = UnixListener::bind(&host).unwrap();
        let meta = fs::symlink_metadata(&host).unwrap();
        let probe = format!(
            "wm=hyprland\nserver=wayvnc\nsocket={}:{}\nresolution=1600x900\n",
            meta.dev(), meta.ino()
        );
        let status = status_from_probe(&cfg, &host, false, Some(&probe));
        assert!(status.running && status.socket_ready && status.healthy);
        assert_eq!(status.active_wm.as_deref(), Some("hyprland"));
        assert!(status.backend.contains("Hyprland"));
        assert_eq!(status.resolution, "1600x900");
        assert!(!status.manifest_current);
        assert_eq!(status.host_socket_path.as_ref(), Some(&host));
    }

    #[test]
    fn xfce_without_viewable_windows_is_running_but_unhealthy() {
        let probe = "server=xvnc\nwm=xfce4\nsocket=1:2\nsocat=1\nresolution=1280x800\nissue=XFCE has no viewable managed windows.\n";
        let status = status_from_probe(&Config::default(), Path::new("/missing"), false, Some(probe));
        assert!(status.running && status.socket_ready);
        assert!(!status.healthy);
        assert!(status.health_issue.unwrap().contains("viewable"));
        assert!(status.host_socket_path.is_none());
    }

    #[test]
    fn stale_or_substituted_host_socket_is_never_a_usable_stream() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("vnc.sock");
        let _server = UnixListener::bind(&path).unwrap();
        let cfg = Config::default();
        for probe in [None, Some(""), Some("server=xvnc\nwm=i3\nsocket=2:1\n")] {
            let s = status_from_probe(&cfg, &path, false, probe);
            assert!(!s.socket_ready && !s.healthy);
            assert!(s.host_socket_path.is_none());
        }
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let meta = fs::metadata(&path).unwrap();
        let probe = format!("server=xvnc\nwm=i3\nsocket={}:{}\n", meta.dev(), meta.ino());
        assert!(!status_from_probe(&cfg, &alias, false, Some(&probe)).socket_ready);
    }

    #[test]
    fn desktop_servers_allow_only_private_streams_and_explicit_resize() {
        let args = build_xvnc_args(1280, 800);
        assert!(args.windows(2).any(|w| w == ["-rfbport", "-1"]));
        assert!(args.iter().any(|a| a == "-AcceptSetDesktopSize=0"));
        let wayvnc = build_wayvnc_launch_cmd().join(" ");
        assert!(wayvnc.contains("--disable-resizing"));
        assert!(wayvnc.contains("--output=HEADLESS-1"));
    }

    #[test]
    fn bundled_wallpaper_is_4k_png_and_wayland_script_avoids_duplicates() {
        // PNG signature + IHDR width/height bytes (big-endian u32 at offsets 16 and 20).
        assert_eq!(&BUNDLED_WALLPAPER[..8], b"\x89PNG\r\n\x1a\n");
        let w = u32::from_be_bytes(BUNDLED_WALLPAPER[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(BUNDLED_WALLPAPER[20..24].try_into().unwrap());
        assert_eq!((w, h), (3840, 2160));
        assert_eq!(bundled_wallpaper_sha256().len(), 64);

        let script = include_str!("wallpaper.sh");
        assert!(script.contains("swaymsg -s \"$sock\" \"output * bg $image fill\""));
        assert!(script.contains("/home/dev/.config/hypr/hyprland.conf"));
        assert!(!script.contains("/home/dev/.config/$1/config"));
    }
}
