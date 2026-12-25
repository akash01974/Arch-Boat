use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

/// Detected GPU vendor from PCI sysfs vendor ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Intel,
    Nvidia,
    Amd,
    Unknown(String),
}

/// Detected `/dev/dri/*` device node and owning GPU info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DriDevice {
    pub path: PathBuf,
    pub gid: u32,
    pub pci_slot: Option<String>,
    pub vendor: GpuVendor,
}

/// Host graphical session protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionType {
    Wayland,
    X11,
    Tty,
    Unknown(String),
}

/// Read-only snapshot of the current host display, audio, and GPU environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostSession {
    pub session_type: SessionType,
    pub desktop: Option<String>,
    pub runtime_dir: Option<PathBuf>,
    pub wayland_display: Option<String>,
    pub wayland_socket: Option<PathBuf>,
    pub wayland_socket_exists: bool,
    pub display: Option<String>,
    pub x11_socket: Option<PathBuf>,
    pub x11_socket_exists: bool,
    pub xauthority: Option<PathBuf>,
    pub pulse_socket: Option<PathBuf>,
    pub pulse_socket_exists: bool,
    pub graphical_session_active: Option<bool>,
    pub dri_devices: Vec<DriDevice>,
}

impl HostSession {
    pub fn x11_mount(&self) -> Option<&Path> {
        self.x11_socket.as_deref().filter(|_| self.x11_socket_exists)
    }
}

/// Parse an X11 `DISPLAY` string (such as `":1"` or `":0.0"`) into `/tmp/.X11-unix` socket filename (`"X1"`).
pub fn parse_x11_socket_name(display: &str) -> Option<String> {
    let trimmed = display.trim();
    let after_colon = trimmed.rsplit(':').next()?;
    let display_num = after_colon.split('.').next()?;
    if display_num.is_empty() || !display_num.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("X{display_num}"))
}

/// Map a sysfs PCI vendor hex ID (such as `"0x8086"`) to `GpuVendor`.
pub fn parse_pci_vendor_hex(raw: &str) -> GpuVendor {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "0x8086" => GpuVendor::Intel,
        "0x10de" => GpuVendor::Nvidia,
        "0x1002" => GpuVendor::Amd,
        other => GpuVendor::Unknown(other.to_string()),
    }
}

fn is_socket_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Check that `path` resolves to an existing Unix domain socket with an active listener.
pub fn is_live_unix_socket(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.file_type().is_socket() {
        return false;
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

fn read_sysfs_gpu_info(sysfs_drm: &Path, node_name: &str) -> (GpuVendor, Option<String>) {
    let dev_dir = sysfs_drm.join(node_name).join("device");
    let vendor = std::fs::read_to_string(dev_dir.join("vendor"))
        .map(|v| parse_pci_vendor_hex(&v))
        .unwrap_or_else(|_| GpuVendor::Unknown("unknown".to_string()));

    let pci_slot = std::fs::read_to_string(dev_dir.join("uevent"))
        .ok()
        .and_then(|uevent| {
            uevent
                .lines()
                .find_map(|line| line.strip_prefix("PCI_SLOT_NAME="))
                .map(|s| s.trim().to_string())
        });

    (vendor, pci_slot)
}

fn collect_dri_devices(dri_root: &Path, sysfs_drm: &Path) -> Vec<DriDevice> {
    let Ok(entries) = std::fs::read_dir(dri_root) else {
        return Vec::new();
    };
    let is_real_dev = dri_root == Path::new("/dev/dri");
    let mut devices = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("card") && !name_str.starts_with("renderD") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let valid_node =
            meta.file_type().is_char_device() || (!is_real_dev && meta.file_type().is_file());
        if !valid_node {
            continue;
        }
        let (vendor, pci_slot) = read_sysfs_gpu_info(sysfs_drm, &name_str);
        devices.push(DriDevice {
            path,
            gid: meta.gid(),
            pci_slot,
            vendor,
        });
    }

    devices.sort_by(|a, b| a.path.cmp(&b.path));
    devices
}

/// Read-only inspection using injected environment, sysfs, and `/dev/dri` paths.
pub fn detect_host_session_with_env(
    env: &dyn Fn(&str) -> Option<String>,
    dri_root: &Path,
    sysfs_drm: &Path,
    x11_dir: &Path,
    graphical_active: Option<bool>,
) -> HostSession {
    let session_type = match env("XDG_SESSION_TYPE")
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wayland") => SessionType::Wayland,
        Some("x11") => SessionType::X11,
        Some("tty") => SessionType::Tty,
        Some(other) if !other.is_empty() => SessionType::Unknown(other.to_string()),
        _ => {
            if env("WAYLAND_DISPLAY").is_some() {
                SessionType::Wayland
            } else if env("DISPLAY").is_some() {
                SessionType::X11
            } else {
                SessionType::Unknown("unset".to_string())
            }
        }
    };

    let desktop = env("XDG_CURRENT_DESKTOP").filter(|s| !s.trim().is_empty());
    let runtime_dir = env("XDG_RUNTIME_DIR")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let wayland_display = env("WAYLAND_DISPLAY").filter(|s| !s.trim().is_empty());

    let wayland_socket = match (&runtime_dir, &wayland_display) {
        (Some(rt), Some(wd)) => Some(rt.join(wd)),
        _ => None,
    };
    let wayland_socket_exists = wayland_socket.as_deref().is_some_and(is_socket_file);

    let display = env("DISPLAY").filter(|s| !s.trim().is_empty());
    let x11_socket = display
        .as_deref()
        .and_then(parse_x11_socket_name)
        .map(|sock| x11_dir.join(sock));
    let x11_socket_exists = x11_socket.as_deref().is_some_and(is_socket_file);

    let xauthority = env("XAUTHORITY")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let pulse_socket = runtime_dir.as_ref().map(|rt| rt.join("pulse/native"));
    let pulse_socket_exists = pulse_socket.as_deref().is_some_and(is_socket_file);

    let dri_devices = collect_dri_devices(dri_root, sysfs_drm);

    HostSession {
        session_type,
        desktop,
        runtime_dir,
        wayland_display,
        wayland_socket,
        wayland_socket_exists,
        display,
        x11_socket,
        x11_socket_exists,
        xauthority,
        pulse_socket,
        pulse_socket_exists,
        graphical_session_active: graphical_active,
        dri_devices,
    }
}

fn query_graphical_session_active() -> Option<bool> {
    let out = Command::new("systemctl")
        .args(["--user", "is-active", "graphical-session.target"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    match stdout.trim() {
        "active" => Some(true),
        "inactive" | "failed" | "deactivating" => Some(false),
        _ => None,
    }
}

/// Read-only inspection of the live host session.
pub fn detect_host_session() -> HostSession {
    detect_host_session_with_env(
        &|k| std::env::var(k).ok(),
        Path::new("/dev/dri"),
        Path::new("/sys/class/drm"),
        Path::new("/tmp/.X11-unix"),
        query_graphical_session_active(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    #[test]
    fn test_detect_session_wayland_xwayland_without_xauth() {
        let tmp = tempdir().unwrap();
        let rt = tmp.path().join("rt");
        let pulse_dir = rt.join("pulse");
        let x11_dir = tmp.path().join("x11");
        std::fs::create_dir_all(&pulse_dir).unwrap();
        std::fs::create_dir_all(&x11_dir).unwrap();

        let _wl = UnixListener::bind(rt.join("wayland-1")).unwrap();
        let _ps = UnixListener::bind(pulse_dir.join("native")).unwrap();
        let _x1 = UnixListener::bind(x11_dir.join("X1")).unwrap();

        let mut env_map = HashMap::new();
        env_map.insert("XDG_SESSION_TYPE", "wayland".to_string());
        env_map.insert("XDG_CURRENT_DESKTOP", "Hyprland".to_string());
        env_map.insert("XDG_RUNTIME_DIR", rt.display().to_string());
        env_map.insert("WAYLAND_DISPLAY", "wayland-1".to_string());
        env_map.insert("DISPLAY", ":1".to_string());

        let sess = detect_host_session_with_env(
            &|k| env_map.get(k).cloned(),
            &tmp.path().join("no-dri"),
            &tmp.path().join("no-drm"),
            &x11_dir,
            Some(true),
        );

        assert_eq!(sess.session_type, SessionType::Wayland);
        assert_eq!(sess.desktop.as_deref(), Some("Hyprland"));
        assert!(sess.wayland_socket_exists);
        assert!(sess.x11_socket_exists);
        assert_eq!(sess.xauthority, None);
        assert!(sess.pulse_socket_exists);
        assert_eq!(sess.graphical_session_active, Some(true));
    }

    #[test]
    fn test_detect_session_x11_only() {
        let tmp = tempdir().unwrap();
        let rt = tmp.path().join("rt");
        let x11_dir = tmp.path().join("x11");
        let xauth_file = tmp.path().join("Xauthority");
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::create_dir_all(&x11_dir).unwrap();
        std::fs::write(&xauth_file, b"cookie").unwrap();
        let _x0 = UnixListener::bind(x11_dir.join("X0")).unwrap();

        let mut env_map = HashMap::new();
        env_map.insert("XDG_SESSION_TYPE", "x11".to_string());
        env_map.insert("XDG_RUNTIME_DIR", rt.display().to_string());
        env_map.insert("DISPLAY", ":0.0".to_string());
        env_map.insert("XAUTHORITY", xauth_file.display().to_string());

        let sess = detect_host_session_with_env(
            &|k| env_map.get(k).cloned(),
            &tmp.path().join("no-dri"),
            &tmp.path().join("no-drm"),
            &x11_dir,
            Some(false),
        );

        assert_eq!(sess.session_type, SessionType::X11);
        assert!(!sess.wayland_socket_exists);
        assert!(sess.x11_socket_exists);
        assert_eq!(sess.xauthority, Some(xauth_file));
        assert!(!sess.pulse_socket_exists);
    }

    #[test]
    fn test_dri_pci_vendor_distinguishes_intel_card1_nvidia_card0() {
        let tmp = tempdir().unwrap();
        let dri = tmp.path().join("dri");
        let sys_drm = tmp.path().join("sys_drm");
        std::fs::create_dir_all(&dri).unwrap();

        std::fs::write(dri.join("card0"), b"").unwrap();
        std::fs::write(dri.join("card1"), b"").unwrap();
        std::fs::write(dri.join("renderD128"), b"").unwrap();
        std::fs::write(dri.join("renderD129"), b"").unwrap();

        for (node, vendor, slot) in [
            ("card0", "0x10de\n", "PCI_SLOT_NAME=0000:01:00.0\n"),
            ("renderD129", "0x10de\n", "PCI_SLOT_NAME=0000:01:00.0\n"),
            ("card1", "0x8086\n", "PCI_SLOT_NAME=0000:00:02.0\n"),
            ("renderD128", "0x8086\n", "PCI_SLOT_NAME=0000:00:02.0\n"),
        ] {
            let dev_dir = sys_drm.join(node).join("device");
            std::fs::create_dir_all(&dev_dir).unwrap();
            std::fs::write(dev_dir.join("vendor"), vendor).unwrap();
            std::fs::write(dev_dir.join("uevent"), slot).unwrap();
        }

        let sess = detect_host_session_with_env(
            &|_| None,
            &dri,
            &sys_drm,
            &tmp.path().join("no-x11"),
            None,
        );

        let card0 = sess.dri_devices.iter().find(|d| d.path.ends_with("card0")).unwrap();
        let card1 = sess.dri_devices.iter().find(|d| d.path.ends_with("card1")).unwrap();
        let r128 = sess.dri_devices.iter().find(|d| d.path.ends_with("renderD128")).unwrap();
        let r129 = sess.dri_devices.iter().find(|d| d.path.ends_with("renderD129")).unwrap();

        assert_eq!(card0.vendor, GpuVendor::Nvidia);
        assert_eq!(card0.pci_slot.as_deref(), Some("0000:01:00.0"));
        assert_eq!(r129.vendor, GpuVendor::Nvidia);
        assert_eq!(card1.vendor, GpuVendor::Intel);
        assert_eq!(card1.pci_slot.as_deref(), Some("0000:00:02.0"));
        assert_eq!(r128.vendor, GpuVendor::Intel);
    }
}
