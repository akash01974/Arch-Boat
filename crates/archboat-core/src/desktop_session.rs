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
        push_unique(&mut pkgs, &["xorg-xprop"]);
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
    // cfg.desktop.wm is added by the config owner; default to xfce4 when absent/empty.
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
    cfg.desktop
        .custom_command
        .iter()
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn session_process_names(wm: &str) -> &'static [&'static str] {
    match normalize_desktop_wm(wm).as_str() {
        DESKTOP_WM_XFCE4 => &["xfce4-session"],
        DESKTOP_WM_I3 => &["i3"],
        DESKTOP_WM_BSPWM => &["bspwm"],
        DESKTOP_WM_OPENBOX => &["openbox"],
        DESKTOP_WM_AWESOME => &["awesome"],
        DESKTOP_WM_FLUXBOX => &["fluxbox"],
        DESKTOP_WM_SWAY => &["sway"],
        DESKTOP_WM_HYPRLAND => &["Hyprland", "hyprland"],
        DESKTOP_WM_CUSTOM => &[],
        _ => &[],
    }
}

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

fn push_env_common(cmd: &mut Vec<String>) {
    cmd.push("env".to_string());
    cmd.push("-u".to_string());
    cmd.push("WAYLAND_DISPLAY".to_string());
    cmd.push("GDK_BACKEND=x11".to_string());
    cmd.push("QT_QPA_PLATFORM=xcb".to_string());
    cmd.push("SDL_VIDEODRIVER=x11".to_string());
}

fn maybe_push_prime(cmd: &mut Vec<String>, use_prime: bool) {
    if use_prime {
        cmd.push("/usr/local/bin/prime".to_string());
    }
}

/// Build the `dbus-run-session startxfce4` command, optionally wrapped in `/usr/local/bin/prime`.
///
/// Explicitly unsets `WAYLAND_DISPLAY` and pins `GDK_BACKEND=x11` / `QT_QPA_PLATFORM=xcb` so
/// XFCE4 and its apps render inside `Xvnc :99` rather than leaking onto the host Wayland session.
pub fn build_xfce_launch_cmd(use_prime: bool) -> Vec<String> {
    let mut cmd = Vec::new();
    push_env_common(&mut cmd);
    maybe_push_prime(&mut cmd, use_prime);
    cmd.push("dbus-run-session".to_string());
    cmd.push("startxfce4".to_string());
    cmd
}

/// Build an X11 WM launch command for the given preset. Runs under dbus-run-session.
pub fn build_x11_wm_launch_cmd(wm: &str, use_prime: bool) -> Vec<String> {
    let mut cmd = Vec::new();
    push_env_common(&mut cmd);
    maybe_push_prime(&mut cmd, use_prime);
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
    use_prime: bool,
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
    maybe_push_prime(&mut cmd, use_prime);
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
    vec![
        "sh".to_string(),
        "-c".to_string(),
        r#"for s in "$XDG_RUNTIME_DIR"/wayland-*; do
            [ -S "$s" ] || continue
            [ "$s" != /tmp/runtime/wayland-0 ] || continue
            basename "$s"
            exit 0
        done
        exit 1"#
            .to_string(),
    ]
}

pub fn build_sway_output_cmd(width: u32, height: u32) -> Vec<String> {
    vec![
        "sh".to_string(),
        "-ec".to_string(),
        r#"for sock in "$XDG_RUNTIME_DIR"/sway-ipc.*.sock; do
             if [ -S "$sock" ]; then exec swaymsg -s "$sock" "$@"; fi
        done
        exit 1"#
            .into(),
        "archboat".into(),
        "output".to_string(),
        "HEADLESS-1".to_string(),
        "resolution".to_string(),
        format!("{width}x{height}"),
    ]
}

pub fn build_hyprland_monitor_cmd(width: u32, height: u32) -> Vec<String> {
    vec![
        "hyprctl".into(),
        "--instance".into(),
        "0".into(),
        "eval".into(),
        format!(
            r#"hl.monitor({{output="WAYLAND-1",mode="{width}x{height}@60",position="auto",scale=1}})"#
        ),
    ]
}

/// Build the wayvnc launch command (Arch wayvnc): `wayvnc unix:<socket-path>`.
/// WAYLAND_DISPLAY must be set in the environment by the caller.
pub fn build_wayvnc_launch_cmd() -> Vec<String> {
    let script = format!(
        "umask 077; rm -f {sock}; exec wayvnc unix:{sock}",
        sock = CONTAINER_VNC_SOCKET
    );
    vec!["sh".to_string(), "-c".to_string(), script]
}

/// Build a custom desktop launch command. Uses cfg.desktop.custom_command; if empty returns error.
pub fn build_custom_launch_cmd(cfg: &Config) -> Result<Vec<String>> {
    let cmd = desktop_custom_command(cfg);
    if cmd.is_empty() {
        return Err(ArchBoatError::Environment(
            "desktop.wm is 'custom' but desktop.custom_command is empty".to_string(),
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

fn is_xvnc_running(container_name: &str, uid: u32, gid: u32) -> Result<bool> {
    let cmd = vec![
        "pgrep".to_string(),
        "-f".to_string(),
        "[X]vnc :99".to_string(),
    ];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

fn is_process_running(container_name: &str, uid: u32, gid: u32, name: &str) -> Result<bool> {
    let cmd = vec!["pgrep".to_string(), "-x".to_string(), name.to_string()];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

fn is_any_session_running(container_name: &str, uid: u32, gid: u32, wm: &str) -> Result<bool> {
    if is_wayland_wm(wm) {
        return Ok(is_process_running(container_name, uid, gid, "wayvnc")?
            && is_session_client_running(container_name, uid, gid, wm)?);
    }
    if !is_xvnc_running(container_name, uid, gid)? {
        return Ok(false);
    }
    if wm == "custom" {
        return Ok(true);
    }
    if !is_session_client_running(container_name, uid, gid, wm)? {
        return Ok(false);
    }
    if wm == "xfce4" {
        let probe = [
            "sh",
            "-c",
            "pgrep -x xfwm4 >/dev/null && xprop -root _NET_CLIENT_LIST | grep -q '0x[1-9a-f]'",
        ]
        .map(String::from);
        return Ok(docker_exec_dev_status(container_name, uid, gid, true, &probe)?.0 == 0);
    }
    Ok(true)
}

fn is_session_client_running(container_name: &str, uid: u32, gid: u32, wm: &str) -> Result<bool> {
    let names = session_process_names(wm);
    if names.is_empty() {
        return Ok(false);
    }
    for name in names {
        if is_process_running(container_name, uid, gid, name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_container_socket(container_name: &str, uid: u32, gid: u32, path: &str) -> Result<bool> {
    let cmd = vec!["test".to_string(), "-S".to_string(), path.to_string()];
    let (code, _) = docker_exec_dev_status(container_name, uid, gid, false, &cmd)?;
    Ok(code == 0)
}

/// Install the desktop packages for the configured WM inside the container and enable desktop mode.
pub fn install_desktop(paths: &Paths, cfg: &mut Config) -> Result<()> {
    crate::packages::ensure_packages_mutable(cfg)?;
    start(paths, cfg, &StartOptions::default())?;
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;

    let pkgs = desktop_packages_for_config(cfg);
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
        pacman: pkgs.clone(),
        aur: Vec::new(),
    };
    manifest.save(&paths.desktop_packages_file)?;
    ensure_desktop_dir(&paths.desktop_dir)?;

    cfg.desktop.enabled = true;
    cfg.save(&paths.config_file)?;

    let wm = desktop_wm(cfg);
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Installed desktop environment (wm={}, {} package(s)) and enabled desktop mode",
            wm,
            pkgs.len()
        ),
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

/// Start the configured desktop session inside the container.
pub fn start_desktop(paths: &Paths, cfg: &Config) -> Result<()> {
    let (w, h) = validate_resolution(&cfg.desktop.resolution)?;
    ensure_desktop_dir(&paths.desktop_dir)?;
    start(paths, cfg, &StartOptions::default())?;

    let (uid, gid) = current_uid_gid();
    let wm = desktop_wm(cfg);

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

    if is_wayland_wm(&wm) {
        start_wayland_desktop(cfg, &wm, uid, gid, w, h)?;
    } else {
        start_x11_desktop(cfg, &wm, uid, gid, w, h)?;
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    while !is_any_session_running(&cfg.container_name, uid, gid, &wm)?
        || !is_live_unix_socket(&paths.desktop_dir.join("vnc.sock"))
    {
        if Instant::now() >= deadline {
            return Err(ArchBoatError::Environment(format!("{wm} did not become ready. Check installed packages, desktop settings and the private display socket.")));
        }
        thread::sleep(Duration::from_millis(200));
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Started desktop session (wm={}, {}x{}, prime={})",
            wm, w, h, cfg.desktop.use_prime
        ),
    );
    Ok(())
}

// Stream the bundled image into guest storage without adding a host bind mount.
fn install_wallpaper(name: &str, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::process::Stdio;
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
            if test -s "$file"; then cat >/dev/null; exit; fi
            tmp=$(mktemp "$dir/.harbor.XXXXXX")
            trap 'rm -f "$tmp"' EXIT
            cat > "$tmp"
            mv -T "$tmp" "$file""#,
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!("../../../gui/public/harbor.png"));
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

fn start_x11_desktop(cfg: &Config, wm: &str, uid: u32, gid: u32, w: u32, h: u32) -> Result<()> {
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

        wait_for_container_socket(
            &cfg.container_name,
            uid,
            gid,
            CONTAINER_VNC_SOCKET,
            Duration::from_secs(5),
        )?;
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

    // Start the session client if not already running.
    if !is_session_client_running(&cfg.container_name, uid, gid, wm)? {
        let launch_cmd = match normalize_desktop_wm(wm).as_str() {
            DESKTOP_WM_XFCE4 => build_xfce_launch_cmd(cfg.desktop.use_prime),
            DESKTOP_WM_I3 | DESKTOP_WM_BSPWM | DESKTOP_WM_OPENBOX | DESKTOP_WM_AWESOME | DESKTOP_WM_FLUXBOX => {
                build_x11_wm_launch_cmd(wm, cfg.desktop.use_prime)
            }
            DESKTOP_WM_CUSTOM => build_custom_launch_cmd(cfg)?,
            _ => {
                return Err(ArchBoatError::Environment(format!(
                    "Unsupported desktop wm '{}'. Supported: xfce4,i3,bspwm,openbox,awesome,fluxbox,sway,hyprland,custom",
                    wm
                )))
            }
        };
        DockerCli::run_capture(&build_desktop_exec_args(
            &cfg.container_name,
            uid,
            gid,
            true,
            true,
            &launch_cmd,
        ))?;
        apply_wallpaper(cfg, wm, uid, gid, None);
        // Give XFCE a moment to map windows; xfwm4 sometimes needs an explicit start.
        if normalize_desktop_wm(wm).as_str() == DESKTOP_WM_XFCE4 {
            let ensure_wm = vec![
                "sh".to_string(),
                "-c".to_string(),
                "sleep 1; if ! pgrep -x xfwm4 >/dev/null 2>&1 && command -v xfwm4 >/dev/null 2>&1; then exec xfwm4 --replace; fi".to_string(),
            ];
            let _ = DockerCli::run_capture(&build_desktop_exec_args(
                &cfg.container_name,
                uid,
                gid,
                true,
                true,
                &ensure_wm,
            ));
        }
    }

    Ok(())
}

fn start_wayland_desktop(cfg: &Config, wm: &str, uid: u32, gid: u32, w: u32, h: u32) -> Result<()> {
    if wm == "hyprland"
        && cfg.mode == crate::security::OperatingMode::Isolated
        && !cfg.desktop.render_node
    {
        return Err(ArchBoatError::Environment("Hyprland needs GPU access. Run archboat desktop wm hyprland --render-node and apply the change, or select Sway for software rendering.".into()));
    }
    // Start compositor if not running.
    if !is_session_client_running(&cfg.container_name, uid, gid, wm)? {
        // Clear stale vnc socket.
        let cleanup_cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("rm -f {CONTAINER_VNC_SOCKET}"),
        ];
        let _ = DockerCli::run_capture(&build_wayland_exec_args(
            &cfg.container_name,
            uid,
            gid,
            false,
            None,
            &cleanup_cmd,
        ));

        let comp_cmd = match normalize_desktop_wm(wm).as_str() {
            DESKTOP_WM_SWAY | DESKTOP_WM_HYPRLAND => {
                build_wayland_wm_launch_cmd(wm, w, h, cfg.desktop.use_prime)
            }
            DESKTOP_WM_CUSTOM => build_custom_launch_cmd(cfg)?,
            _ => {
                return Err(ArchBoatError::Environment(format!(
                    "Unsupported Wayland desktop wm '{}'. Supported: sway,hyprland,custom",
                    wm
                )))
            }
        };
        DockerCli::run_capture(&build_wayland_exec_args(
            &cfg.container_name,
            uid,
            gid,
            true,
            None,
            &comp_cmd,
        ))?;
    }

    let wayland_display =
        wait_for_wayland_socket(&cfg.container_name, uid, gid, Duration::from_secs(10))?;

    // Apply output size for known compositors (best effort).
    match normalize_desktop_wm(wm).as_str() {
        DESKTOP_WM_SWAY => {
            let cmd = build_sway_output_cmd(w, h);
            let _ = DockerCli::run_capture(&build_wayland_exec_args(
                &cfg.container_name,
                uid,
                gid,
                false,
                Some(&wayland_display),
                &cmd,
            ));
        }
        DESKTOP_WM_HYPRLAND => {
            let cmd = build_hyprland_monitor_cmd(w, h);
            let _ = DockerCli::run_capture(&build_wayland_exec_args(
                &cfg.container_name,
                uid,
                gid,
                false,
                Some(&wayland_display),
                &cmd,
            ));
        }
        _ => {}
    }

    // Start wayvnc bound to the compositor socket, serving the unix VNC socket.
    if !is_process_running(&cfg.container_name, uid, gid, "wayvnc")? {
        apply_wallpaper(cfg, wm, uid, gid, Some(&wayland_display));
        let wayvnc_cmd = build_wayvnc_launch_cmd();
        DockerCli::run_capture(&build_wayland_exec_args(
            &cfg.container_name,
            uid,
            gid,
            true,
            Some(&wayland_display),
            &wayvnc_cmd,
        ))?;
        wait_for_container_socket(
            &cfg.container_name,
            uid,
            gid,
            CONTAINER_VNC_SOCKET,
            Duration::from_secs(5),
        )?;
    }

    Ok(())
}

/// Build the shell command to cleanly stop desktop session processes inside the container.
pub fn build_stop_desktop_cmd() -> Vec<String> {
    let script = format!(
        concat!(
            "pkill -TERM -x xfce4-session >/dev/null 2>&1 || true; ",
            "pkill -TERM -x vncconfig >/dev/null 2>&1 || true; ",
            "pkill -TERM -x i3 >/dev/null 2>&1 || true; ",
            "pkill -TERM -x bspwm >/dev/null 2>&1 || true; ",
            "pkill -TERM -x sxhkd >/dev/null 2>&1 || true; ",
            "pkill -TERM -x openbox >/dev/null 2>&1 || true; ",
            "pkill -TERM -x openbox-session >/dev/null 2>&1 || true; ",
            "pkill -TERM -x awesome >/dev/null 2>&1 || true; ",
            "pkill -TERM -x fluxbox >/dev/null 2>&1 || true; ",
            "pkill -TERM -x startfluxbox >/dev/null 2>&1 || true; ",
            "pkill -TERM -x sway >/dev/null 2>&1 || true; ",
            "pkill -TERM -x Hyprland >/dev/null 2>&1 || true; ",
            "pkill -TERM -x hyprland >/dev/null 2>&1 || true; ",

            "pkill -TERM -x wayvnc >/dev/null 2>&1 || true; ",
            "pkill -TERM -f '[X]vnc :99' >/dev/null 2>&1 || true; ",
            "i=0; while [ $i -lt 20 ] && pgrep -f '[X]vnc :99' >/dev/null 2>&1; do sleep 0.1; i=$((i+1)); done; ",
            "pkill -KILL -f '[X]vnc :99' >/dev/null 2>&1 || true; ",
            "pkill -KILL -x wayvnc >/dev/null 2>&1 || true; ",
            "rm -f {sock} /tmp/.X99-lock /tmp/.X11-unix/X99"
        ),
        sock = CONTAINER_VNC_SOCKET
    );
    vec!["sh".to_string(), "-c".to_string(), script]
}

/// Cleanly stop the desktop session inside the container and remove stale sockets/locks.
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

/// Query installation, runtime, socket, GPU renderer, and audio status.
pub fn desktop_status(paths: &Paths, cfg: &Config) -> Result<DesktopStatus> {
    let wm = desktop_wm(cfg);
    let installed = paths.desktop_packages_file.is_file();
    let host_sock = paths.desktop_dir.join("vnc.sock");
    let host_sock_live = is_live_unix_socket(&host_sock);

    let container_running = inspect_container(&cfg.container_name)?
        .map(|info| info.running)
        .unwrap_or(false);

    let backend = desktop_backend_name_for_wm(&wm);

    if !container_running {
        return Ok(DesktopStatus {
            installed,
            running: false,
            socket_ready: false,
            host_socket_path: None,
            resolution: cfg.desktop.resolution.clone(),
            backend,
            gpu_renderer: None,
            audio_ready: false,
        });
    }

    let (uid, gid) = current_uid_gid();
    let running = is_any_session_running(&cfg.container_name, uid, gid, &wm).unwrap_or(false);
    let container_sock_ready =
        is_container_socket(&cfg.container_name, uid, gid, CONTAINER_VNC_SOCKET).unwrap_or(false);
    let socket_ready = host_sock_live && container_sock_ready;
    let running = running && socket_ready;
    let installed = installed || (cfg.desktop.enabled && running);
    let host_socket_path = if host_sock_live {
        Some(host_sock)
    } else {
        None
    };

    let gpu_renderer = if running && !is_wayland_wm(&wm) {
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
        backend,
        gpu_renderer,
        audio_ready,
    })
}

/// Validate and persist a new desktop resolution, applying it live when running.
pub fn set_desktop_resolution(paths: &Paths, cfg: &mut Config, res: &str) -> Result<()> {
    let (w, h) = validate_resolution(res)?;
    let normalized = format!("{w}x{h}");
    cfg.desktop.resolution = normalized.clone();
    cfg.save(&paths.config_file)?;

    if let Some(info) = inspect_container(&cfg.container_name)? {
        if info.running {
            let (uid, gid) = current_uid_gid();
            let wm = desktop_wm(cfg);
            if is_any_session_running(&cfg.container_name, uid, gid, &wm)? {
                if is_wayland_wm(&wm) {
                    // Best-effort: apply output resize for known compositors.
                    if let Ok(wayland_display) = wait_for_wayland_socket(
                        &cfg.container_name,
                        uid,
                        gid,
                        Duration::from_secs(2),
                    ) {
                        match normalize_desktop_wm(&wm).as_str() {
                            DESKTOP_WM_SWAY => {
                                let cmd = build_sway_output_cmd(w, h);
                                let _ = DockerCli::run_capture(&build_wayland_exec_args(
                                    &cfg.container_name,
                                    uid,
                                    gid,
                                    false,
                                    Some(&wayland_display),
                                    &cmd,
                                ));
                            }
                            DESKTOP_WM_HYPRLAND => {
                                let cmd = build_hyprland_monitor_cmd(w, h);
                                let _ = DockerCli::run_capture(&build_wayland_exec_args(
                                    &cfg.container_name,
                                    uid,
                                    gid,
                                    false,
                                    Some(&wayland_display),
                                    &cmd,
                                ));
                            }
                            _ => {}
                        }
                    }
                } else if is_xvnc_running(&cfg.container_name, uid, gid)? {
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
    fn test_wayvnc_command_is_arch_unix_socket_form() {
        let cmd = build_wayvnc_launch_cmd();
        assert_eq!(cmd[0], "sh");
        assert!(cmd[2].contains("exec wayvnc unix:/tmp/runtime/desktop/vnc.sock"));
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
}
