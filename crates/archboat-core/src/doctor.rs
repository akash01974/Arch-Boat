use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use crate::config::{Config, Paths};
use crate::docker::{inspect_container, ContainerInspectInfo};
use crate::security::{
    probe_host_security_support, HostSecuritySupport, NetworkMode, OperatingMode,
};
use crate::session::{detect_host_session, DriDevice, GpuVendor, HostSession, SessionType};

const GIB: u64 = 1024 * 1024 * 1024;
const MIN_FAIL_BYTES: u64 = 5 * GIB;
const MIN_WARN_BYTES: u64 = 15 * GIB;

pub const SECURITY_NOTICE: &str =
    "ArchBoat is NOT a security sandbox; docker group membership is equivalent to root access on the host.";

/// Diagnostic status for each check in `archboat doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    NotApplicable,
}

/// Single diagnostic check item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    pub id: String,
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    pub details: Vec<String>,
    pub fix: Option<String>,
}

/// Full read-only environment diagnostic report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub checks: Vec<CheckResult>,
    pub security_notice: String,
    pub has_failures: bool,
    pub has_warnings: bool,
}

/// Read-only inspection status of existing resources matching configured ArchBoat names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExistingResourceState {
    Absent,
    Managed,
    Unlabeled,
}

pub fn evaluate_docker_status(
    version_out: Option<&str>,
    info_ok: bool,
    info_err: Option<&str>,
    docker_root_dir: Option<&str>,
) -> CheckResult {
    let Some(version) = version_out.map(str::trim).filter(|s| !s.is_empty()) else {
        return CheckResult {
            id: "docker".to_string(),
            name: "Docker Engine".to_string(),
            status: CheckStatus::Fail,
            summary: "docker CLI not found in PATH".to_string(),
            details: Vec::new(),
            fix: Some(
                "Install and enable Docker: sudo pacman -S --needed docker && sudo systemctl enable --now docker && sudo usermod -aG docker $USER"
                    .to_string(),
            ),
        };
    };

    if !info_ok {
        let err = info_err.unwrap_or("unknown Docker error").trim();
        let lower = err.to_ascii_lowercase();
        let fix = if lower.contains("permission denied") {
            "Add your user to the docker group (note: docker group is root-equivalent) and re-login: sudo usermod -aG docker $USER"
        } else {
            "Start the Docker daemon: sudo systemctl enable --now docker"
        };
        return CheckResult {
            id: "docker".to_string(),
            name: "Docker Engine".to_string(),
            status: CheckStatus::Fail,
            summary: format!("{version} installed, but daemon is unreachable"),
            details: vec![err.to_string()],
            fix: Some(fix.to_string()),
        };
    }

    let mut details = vec![version.to_string()];
    if let Some(root) = docker_root_dir.filter(|s| !s.is_empty()) {
        details.push(format!("Docker Root Dir: {root}"));
    }
    details.push(SECURITY_NOTICE.to_string());

    CheckResult {
        id: "docker".to_string(),
        name: "Docker Engine".to_string(),
        status: CheckStatus::Pass,
        summary: format!("{version} reachable without sudo"),
        details,
        fix: None,
    }
}

pub fn evaluate_gpu_status(
    dri: &[DriDevice],
    has_nvidia_dev: bool,
    nvidia_ctk_present: bool,
    nvidia_runtime_registered: bool,
) -> CheckResult {
    let has_nvidia = has_nvidia_dev || dri.iter().any(|d| d.vendor == GpuVendor::Nvidia);
    let has_intel = dri.iter().any(|d| d.vendor == GpuVendor::Intel);

    let mut details: Vec<String> = dri
        .iter()
        .map(|d| {
            let slot = d.pci_slot.as_deref().unwrap_or("unknown-pci");
            format!("{} ({:?}, pci={}, gid={})", d.path.display(), d.vendor, slot, d.gid)
        })
        .collect();

    if dri.is_empty() && !has_nvidia_dev {
        return CheckResult {
            id: "gpu".to_string(),
            name: "GPU & Container Toolkit".to_string(),
            status: CheckStatus::Fail,
            summary: "No /dev/dri render nodes or NVIDIA devices detected".to_string(),
            details,
            fix: Some("Ensure host GPU kernel drivers (i915/xe/amdgpu/nvidia) are loaded and user is in video/render groups.".to_string()),
        };
    }

    if has_nvidia && (!nvidia_ctk_present || !nvidia_runtime_registered) {
        details.push(format!(
            "nvidia-ctk present: {nvidia_ctk_present}; Docker nvidia runtime registered: {nvidia_runtime_registered}"
        ));
        details.push(
            "Intel-only fallback (Decision 1A) allows Milestones 1-2, but Milestone 3 (prime GPU offload) cannot pass without nvidia-container-toolkit."
                .to_string(),
        );
        return CheckResult {
            id: "gpu".to_string(),
            name: "GPU & Container Toolkit".to_string(),
            status: CheckStatus::Warn,
            summary: "NVIDIA GPU detected, but NVIDIA Container Toolkit is not configured (Intel fallback active; required for Milestone 3)"
                .to_string(),
            details,
            fix: Some(
                "Back up /etc/docker/daemon.json if present, then run:\n  sudo pacman -S --needed nvidia-container-toolkit\n  sudo nvidia-ctk runtime configure --runtime=docker\n  sudo systemctl restart docker"
                    .to_string(),
            ),
        };
    }

    let summary = match (has_intel, has_nvidia) {
        (true, true) => "Intel iGPU + NVIDIA dGPU ready with NVIDIA Container Toolkit",
        (false, true) => "NVIDIA GPU ready with NVIDIA Container Toolkit",
        (true, false) => "Intel iGPU DRI devices ready (Intel-only host)",
        (false, false) => "DRI devices detected",
    };

    CheckResult {
        id: "gpu".to_string(),
        name: "GPU & Container Toolkit".to_string(),
        status: CheckStatus::Pass,
        summary: summary.to_string(),
        details,
        fix: None,
    }
}

pub fn evaluate_display_status(session: &HostSession) -> CheckResult {
    let mut details = Vec::new();
    details.push(format!("Session type: {:?}", session.session_type));
    if let Some(desktop) = &session.desktop {
        details.push(format!("Desktop: {desktop}"));
    }
    if let Some(wl) = &session.wayland_display {
        let state = if session.wayland_socket_exists { "ready" } else { "missing" };
        details.push(format!("Wayland: {wl} ({state})"));
    }
    if let Some(disp) = &session.display {
        let state = if session.x11_socket_exists { "ready" } else { "missing" };
        details.push(format!("X11/XWayland DISPLAY={disp} ({state})"));
    }
    match &session.xauthority {
        Some(p) if p.exists() => details.push(format!("XAUTHORITY: {}", p.display())),
        Some(p) => details.push(format!("XAUTHORITY points to missing file: {}", p.display())),
        None => details.push("XAUTHORITY unset (rootless XWayland OK; no xhost + needed)".to_string()),
    }

    let any_ready = session.wayland_socket_exists || session.x11_socket_exists;
    if !any_ready {
        return CheckResult {
            id: "display".to_string(),
            name: "Display & Session".to_string(),
            status: CheckStatus::Fail,
            summary: "No active Wayland or X11 display socket detected".to_string(),
            details,
            fix: Some("Run archboat doctor from inside your active graphical desktop session.".to_string()),
        };
    }

    if session.session_type == SessionType::Wayland && !session.wayland_socket_exists {
        return CheckResult {
            id: "display".to_string(),
            name: "Display & Session".to_string(),
            status: CheckStatus::Warn,
            summary: "Wayland session reported, but Wayland socket missing (X11 socket available)"
                .to_string(),
            details,
            fix: Some("Verify $XDG_RUNTIME_DIR and $WAYLAND_DISPLAY match your compositor socket.".to_string()),
        };
    }

    let desktop_label = session.desktop.as_deref().unwrap_or("unknown desktop");
    CheckResult {
        id: "display".to_string(),
        name: "Display & Session".to_string(),
        status: CheckStatus::Pass,
        summary: format!("{:?} ({desktop_label}) sockets ready", session.session_type),
        details,
        fix: None,
    }
}

pub fn evaluate_audio_status(session: &HostSession, pactl_server: Option<&str>) -> CheckResult {
    if !session.pulse_socket_exists {
        return CheckResult {
            id: "audio".to_string(),
            name: "Audio (PipeWire / Pulse)".to_string(),
            status: CheckStatus::Fail,
            summary: "PulseAudio/PipeWire socket ($XDG_RUNTIME_DIR/pulse/native) not found"
                .to_string(),
            details: session
                .pulse_socket
                .as_ref()
                .map(|p| vec![format!("Expected socket: {}", p.display())])
                .unwrap_or_default(),
            fix: Some(
                "Install/start pipewire-pulse: sudo pacman -S --needed pipewire-pulse && systemctl --user enable --now pipewire-pulse"
                    .to_string(),
            ),
        };
    }

    let mut details = Vec::new();
    if let Some(p) = &session.pulse_socket {
        details.push(format!("Socket: {}", p.display()));
    }
    if let Some(srv) = pactl_server.filter(|s| !s.is_empty()) {
        details.push(format!("Server: {srv}"));
    }

    CheckResult {
        id: "audio".to_string(),
        name: "Audio (PipeWire / Pulse)".to_string(),
        status: CheckStatus::Pass,
        summary: pactl_server
            .filter(|s| !s.is_empty())
            .map(|s| format!("{s} socket ready"))
            .unwrap_or_else(|| "Pulse socket ready".to_string()),
        details,
        fix: None,
    }
}

pub fn evaluate_disk_status(avail_bytes: u64, total_bytes: u64, mount_label: &str) -> CheckResult {
    let avail_gib = avail_bytes as f64 / GIB as f64;
    let total_gib = total_bytes as f64 / GIB as f64;
    let used_pct = if total_bytes > 0 {
        ((total_bytes.saturating_sub(avail_bytes)) as f64 / total_bytes as f64) * 100.0
    } else {
        0.0
    };

    let (status, fix) = if avail_bytes < MIN_FAIL_BYTES {
        (
            CheckStatus::Fail,
            Some("Free up disk space on '/' before creating or pulling the ArchBoat container (< 5 GiB free).".to_string()),
        )
    } else if avail_bytes < MIN_WARN_BYTES {
        (
            CheckStatus::Warn,
            Some("Disk space is below 15 GiB; note ArchBoat enforces a 10 GiB free-space gate before pulls/builds.".to_string()),
        )
    } else {
        (CheckStatus::Pass, None)
    };

    CheckResult {
        id: "disk".to_string(),
        name: format!("Disk Space ({mount_label})"),
        status,
        summary: format!("{avail_gib:.2} GiB free of {total_gib:.1} GiB ({used_pct:.1}% used)"),
        details: vec![format!("Mount inspected: {mount_label}")],
        fix,
    }
}

pub fn evaluate_graphical_session_status(active: Option<bool>) -> CheckResult {
    match active {
        Some(true) => CheckResult {
            id: "graphical_session".to_string(),
            name: "User Systemd Graphical Target".to_string(),
            status: CheckStatus::Pass,
            summary: "graphical-session.target is active (autostart ordering verified)".to_string(),
            details: Vec::new(),
            fix: None,
        },
        Some(false) => CheckResult {
            id: "graphical_session".to_string(),
            name: "User Systemd Graphical Target".to_string(),
            status: CheckStatus::Warn,
            summary: "graphical-session.target is inactive; autostart unit would wait/not trigger automatically"
                .to_string(),
            details: Vec::new(),
            fix: Some("Ensure your compositor activates systemd user graphical-session.target if you enable autostart.".to_string()),
        },
        None => CheckResult {
            id: "graphical_session".to_string(),
            name: "User Systemd Graphical Target".to_string(),
            status: CheckStatus::Warn,
            summary: "Could not query systemctl --user graphical-session.target".to_string(),
            details: Vec::new(),
            fix: Some("Check user systemd status with: systemctl --user status graphical-session.target".to_string()),
        },
    }
}

pub fn check_unlabeled_archboat_resources(
    cfg: &Config,
    container: ExistingResourceState,
    image: ExistingResourceState,
    volume: ExistingResourceState,
) -> CheckResult {
    let mut unlabeled = Vec::new();
    if container == ExistingResourceState::Unlabeled {
        unlabeled.push(format!("container '{}'", cfg.container_name));
    }
    if image == ExistingResourceState::Unlabeled {
        unlabeled.push(format!("image '{}'", cfg.image_name));
    }
    if volume == ExistingResourceState::Unlabeled {
        unlabeled.push(format!("volume '{}'", cfg.home_volume));
    }

    if unlabeled.is_empty() {
        return CheckResult {
            id: "existing_resources".to_string(),
            name: "Existing Resource Labels".to_string(),
            status: CheckStatus::Pass,
            summary: "No unlabeled conflicting ArchBoat Docker resources found".to_string(),
            details: Vec::new(),
            fix: None,
        };
    }

    CheckResult {
        id: "existing_resources".to_string(),
        name: "Existing Resource Labels".to_string(),
        status: CheckStatus::Warn,
        summary: format!(
            "Found existing unlabeled Docker resource(s) matching config: {}",
            unlabeled.join(", ")
        ),
        details: unlabeled
            .into_iter()
            .map(|r| format!("Unlabeled {r} lacks archboat.managed=true and will not be overwritten or deleted automatically"))
            .collect(),
        fix: Some(
            "Inspect and either rename/remove those resources manually (e.g. if created earlier by archboat.sh) or change container_name/home_volume in config.toml."
                .to_string(),
        ),
    }
}

fn find_in_path(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(binary);
        candidate.is_file()
    })
}

fn probe_docker() -> (Option<String>, bool, Option<String>, Option<String>, bool) {
    let version_out = Command::new("docker")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    if version_out.is_none() {
        return (None, false, None, None, false);
    }

    match Command::new("docker")
        .args([
            "info",
            "--format",
            "{{.DockerRootDir}}|{{range $k, $v := .Runtimes}}{{$k}},{{end}}",
        ])
        .output()
    {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut parts = stdout.trim().splitn(2, '|');
            let root_dir = parts
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let runtimes = parts.next().unwrap_or("");
            let has_nvidia_runtime = runtimes.split(',').any(|r| r.trim() == "nvidia");
            (version_out, true, None, root_dir, has_nvidia_runtime)
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            (version_out, false, Some(err), None, false)
        }
        Err(err) => (version_out, false, Some(err.to_string()), None, false),
    }
}

fn probe_pactl_server() -> Option<String> {
    let out = Command::new("pactl").arg("info").output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("Server Name:"))
        .map(|s| s.trim().to_string())
}

fn probe_statvfs(path: &Path) -> Option<(u64, u64)> {
    let mut candidate = path;
    loop {
        if let Ok(cstr) = CString::new(candidate.as_os_str().as_bytes()) {
            let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::statvfs(cstr.as_ptr(), &mut stat) };
            if rc == 0 {
                let block_size = if stat.f_frsize > 0 {
                    stat.f_frsize as u64
                } else {
                    stat.f_bsize as u64
                };
                let avail = (stat.f_bavail as u64).saturating_mul(block_size);
                let total = (stat.f_blocks as u64).saturating_mul(block_size);
                return Some((avail, total));
            }
        }
        candidate = candidate.parent()?;
    }
}

fn inspect_managed_label(args: &[&str]) -> ExistingResourceState {
    let Ok(out) = Command::new("docker").args(args).output() else {
        return ExistingResourceState::Absent;
    };
    if !out.status.success() {
        return ExistingResourceState::Absent;
    }
    let val = String::from_utf8_lossy(&out.stdout);
    if val.trim() == "true" {
        ExistingResourceState::Managed
    } else {
        ExistingResourceState::Unlabeled
    }
}

/// Execute all read-only environment checks on the current host.
pub fn run_checks(paths: &Paths) -> DoctorReport {
    let cfg = Config::load_or_default(&paths.config_file).unwrap_or_default();
    let session = detect_host_session();
    let (version_out, info_ok, info_err, docker_root_dir, nvidia_runtime_registered) =
        probe_docker();

    let has_nvidia_dev = Path::new("/dev/nvidia0").exists() || Path::new("/dev/nvidiactl").exists();
    let nvidia_ctk_present = find_in_path("nvidia-ctk");

    let docker_check = evaluate_docker_status(
        version_out.as_deref(),
        info_ok,
        info_err.as_deref(),
        docker_root_dir.as_deref(),
    );
    let mut gpu_check = evaluate_gpu_status(
        &session.dri_devices,
        has_nvidia_dev,
        nvidia_ctk_present,
        nvidia_runtime_registered,
    );
    gpu_check.details.push(format!(
        "/etc/docker/daemon.json exists: {}",
        Path::new("/etc/docker/daemon.json").exists()
    ));
    let display_check = evaluate_display_status(&session);
    let pactl_server = probe_pactl_server();
    let audio_check = evaluate_audio_status(&session, pactl_server.as_deref());
    let graphical_check = evaluate_graphical_session_status(session.graphical_session_active);

    let disk_target = docker_root_dir
        .as_deref()
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/"));
    let root_stat = probe_statvfs(disk_target);
    let disk_check = match root_stat {
        Some((avail, total)) => evaluate_disk_status(avail, total, "/"),
        None => CheckResult {
            id: "disk".to_string(),
            name: "Disk Space (/)".to_string(),
            status: CheckStatus::Warn,
            summary: "Could not read filesystem free space via statvfs".to_string(),
            details: Vec::new(),
            fix: None,
        },
    };
    let home_disk_check = probe_statvfs(&paths.data_dir).and_then(|(avail, total)| {
        if root_stat == Some((avail, total)) {
            None
        } else {
            let mut chk = evaluate_disk_status(avail, total, "$HOME");
            chk.id = "disk_home".to_string();
            Some(chk)
        }
    });

    let existing_check = if info_ok {
        let c_state = inspect_managed_label(&[
            "container",
            "inspect",
            "--format",
            "{{index .Config.Labels \"archboat.managed\"}}",
            &cfg.container_name,
        ]);
        let i_state = inspect_managed_label(&[
            "image",
            "inspect",
            "--format",
            "{{index .Config.Labels \"archboat.managed\"}}",
            &cfg.image_name,
        ]);
        let v_state = inspect_managed_label(&[
            "volume",
            "inspect",
            "--format",
            "{{index .Labels \"archboat.managed\"}}",
            &cfg.home_volume,
        ]);
        check_unlabeled_archboat_resources(&cfg, c_state, i_state, v_state)
    } else {
        CheckResult {
            id: "existing_resources".to_string(),
            name: "Existing Resource Labels".to_string(),
            status: CheckStatus::Warn,
            summary: "Skipped Docker label inspection because daemon is unreachable".to_string(),
            details: Vec::new(),
            fix: None,
        }
    };

    let mut checks = vec![
        docker_check,
        gpu_check,
        display_check,
        audio_check,
        disk_check,
    ];
    if let Some(home_chk) = home_disk_check {
        checks.push(home_chk);
    }
    checks.push(graphical_check);
    checks.push(existing_check);

    let container_info = if info_ok {
        inspect_container(&cfg.container_name).ok().flatten()
    } else {
        None
    };
    let host_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let sec_support = probe_host_security_support();
    checks.extend(evaluate_container_security_checks(
        &cfg,
        container_info.as_ref(),
        host_home.as_deref(),
        sec_support,
    ));

    let has_failures = checks.iter().any(|c| c.status == CheckStatus::Fail);
    let has_warnings = checks.iter().any(|c| c.status == CheckStatus::Warn);

    DoctorReport {
        checks,
        security_notice: SECURITY_NOTICE.to_string(),
        has_failures,
        has_warnings,
    }
}

/// Evaluate container security posture (user, privileged, capabilities, no-new-privileges,
/// seccomp/AppArmor, docker.sock, host home mount, read-only rootfs, resource limits, network,
/// and mounted host sockets).
pub fn evaluate_container_security_checks(
    cfg: &Config,
    container: Option<&ContainerInspectInfo>,
    host_home: Option<&Path>,
    support: HostSecuritySupport,
) -> Vec<CheckResult> {
    let Some(info) = container else {
        return vec![CheckResult {
            id: "security_posture".to_string(),
            name: "Container Security Posture".to_string(),
            status: CheckStatus::NotApplicable,
            summary: format!(
                "Container '{}' is not created yet (configured mode: {})",
                cfg.container_name,
                cfg.mode.as_str()
            ),
            details: Vec::new(),
            fix: None,
        }];
    };

    let sec = &info.security;
    let hardened = cfg.mode == OperatingMode::Hardened;
    let mut out = Vec::new();

    // 1. Container user is non-root
    let user_lower = sec.user.trim().to_ascii_lowercase();
    let is_root_user = user_lower == "root" || user_lower == "0" || user_lower.starts_with("0:");
    let user_status = if is_root_user {
        CheckStatus::Fail
    } else if !sec.user.trim().is_empty() {
        CheckStatus::Pass
    } else if cfg.mode.is_sandbox() {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    out.push(CheckResult {
        id: "sec_user".to_string(),
        name: "Container User (Non-Root)".to_string(),
        status: user_status,
        summary: if sec.user.trim().is_empty() {
            "Image default user (dev)".to_string()
        } else {
            format!("Explicit non-root UID:GID '{}'", sec.user)
        },
        details: Vec::new(),
        fix: None,
    });

    // 2. Privileged mode disabled
    out.push(CheckResult {
        id: "sec_privileged".to_string(),
        name: "Privileged Mode Disabled".to_string(),
        status: if sec.privileged {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        },
        summary: if sec.privileged {
            "Container is running with --privileged!".to_string()
        } else {
            "Privileged mode is disabled".to_string()
        },
        details: Vec::new(),
        fix: None,
    });

    // 3. Linux capabilities restricted
    let drops_all = sec
        .cap_drop
        .iter()
        .any(|c| c.eq_ignore_ascii_case("ALL"));
    let caps_status = if drops_all {
        CheckStatus::Pass
    } else if hardened {
        CheckStatus::Fail
    } else {
        CheckStatus::Warn
    };
    out.push(CheckResult {
        id: "sec_caps".to_string(),
        name: "Linux Capabilities".to_string(),
        status: caps_status,
        summary: if drops_all {
            if sec.cap_add.is_empty() {
                "All Linux capabilities dropped (--cap-drop ALL)".to_string()
            } else {
                format!("Dropped ALL; added: {}", sec.cap_add.join(", "))
            }
        } else {
            "Default Docker capabilities active (enable Hardened Mode to drop ALL)".to_string()
        },
        details: Vec::new(),
        fix: if !drops_all {
            Some("archboat sandbox enable".to_string())
        } else {
            None
        },
    });

    // 4. no-new-privileges
    let has_nnp = sec
        .security_opt
        .iter()
        .any(|o| o.to_ascii_lowercase().contains("no-new-privileges"));
    out.push(CheckResult {
        id: "sec_nnp".to_string(),
        name: "No-New-Privileges".to_string(),
        status: if has_nnp {
            CheckStatus::Pass
        } else if hardened {
            CheckStatus::Fail
        } else {
            CheckStatus::Warn
        },
        summary: if has_nnp {
            "no-new-privileges enabled".to_string()
        } else {
            "no-new-privileges not set".to_string()
        },
        details: Vec::new(),
        fix: None,
    });

    // 5. Seccomp & AppArmor
    let has_unconfined_seccomp = sec
        .security_opt
        .iter()
        .any(|o| o.to_ascii_lowercase().contains("seccomp=unconfined"));
    let aa_detail = if support.apparmor_available {
        let has_aa = sec
            .security_opt
            .iter()
            .any(|o| o.to_ascii_lowercase().contains("apparmor="));
        format!("AppArmor: {}", if has_aa { "enabled" } else { "available, not set" })
    } else {
        "AppArmor: Not Applicable (not active on host kernel)".to_string()
    };
    out.push(CheckResult {
        id: "sec_mac".to_string(),
        name: "Seccomp & AppArmor".to_string(),
        status: if has_unconfined_seccomp || !support.seccomp_builtin {
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        },
        summary: if has_unconfined_seccomp {
            "Seccomp is unconfined".to_string()
        } else {
            "Docker seccomp profile active".to_string()
        },
        details: vec![aa_detail],
        fix: None,
    });

    // 6. No Docker socket mounted
    let has_docker_sock = sec.mounts.iter().any(|m| {
        m.source.contains("docker.sock") || m.destination.contains("docker.sock")
    });
    out.push(CheckResult {
        id: "sec_docker_sock".to_string(),
        name: "Docker Socket Isolation".to_string(),
        status: if has_docker_sock {
            CheckStatus::Fail
        } else {
            CheckStatus::Pass
        },
        summary: if has_docker_sock {
            "Docker socket is mounted inside container!".to_string()
        } else {
            "Docker socket is not mounted".to_string()
        },
        details: Vec::new(),
        fix: None,
    });

    // 7. Host home directory not mounted
    let host_home_mounts: Vec<String> = if let Some(home) = host_home {
        sec.mounts
            .iter()
            .filter(|m| {
                m.mount_type == "bind"
                    && Path::new(&m.source).starts_with(home)
                    && m.destination != "/tmp/runtime/wayland-0"
                    && m.destination != "/tmp/xauth"
                    && m.destination != "/tmp/runtime/pulse-dir"
                    && m.destination != "/tmp/runtime/desktop"
                    && m.destination != "/tmp/runtime/proxy"
            })
            .map(|m| format!("{} -> {}", m.source, m.destination))
            .collect()
    } else {
        Vec::new()
    };
    out.push(CheckResult {
        id: "sec_host_home".to_string(),
        name: "Host Home Directory Isolation".to_string(),
        status: if host_home_mounts.is_empty() {
            CheckStatus::Pass
        } else if cfg.mode.is_sandbox() {
            CheckStatus::Fail
        } else {
            CheckStatus::Warn
        },
        summary: if host_home_mounts.is_empty() {
            "Host home directory is not mounted".to_string()
        } else {
            format!("{} shared host path(s) mounted", host_home_mounts.len())
        },
        details: host_home_mounts,
        fix: None,
    });

    // 8. Read-only rootfs
    let ro_status = if !hardened || !cfg.sandbox.read_only_rootfs {
        CheckStatus::NotApplicable
    } else if sec.readonly_rootfs {
        CheckStatus::Pass
    } else {
        CheckStatus::Fail
    };
    out.push(CheckResult {
        id: "sec_ro_rootfs".to_string(),
        name: "Read-Only Root Filesystem".to_string(),
        status: ro_status,
        summary: match ro_status {
            CheckStatus::Pass => "Root filesystem is mounted read-only".to_string(),
            CheckStatus::Fail => "Configured read-only rootfs is NOT active on container".to_string(),
            CheckStatus::NotApplicable => "Not enabled in current configuration".to_string(),
            CheckStatus::Warn => String::new(),
        },
        details: Vec::new(),
        fix: None,
    });

    // 9. Resource limits
    let has_mem = sec.memory > 0;
    let has_pids = sec.pids_limit.is_some_and(|p| p > 0);
    let has_cpu = sec.nano_cpus > 0;
    let limits_status = if cfg.mode.is_sandbox() {
        if has_mem && has_pids {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        }
    } else if has_mem {
        CheckStatus::Pass
    } else {
        CheckStatus::Warn
    };
    out.push(CheckResult {
        id: "sec_limits".to_string(),
        name: "Resource Limits".to_string(),
        status: limits_status,
        summary: format!(
            "Memory: {} MiB | CPUs: {} | PIDs limit: {}",
            sec.memory / (1024 * 1024),
            if has_cpu {
                format!("{:.2}", sec.nano_cpus as f64 / 1e9)
            } else {
                "unlimited".to_string()
            },
            sec.pids_limit
                .filter(|&p| p > 0)
                .map(|p| p.to_string())
                .unwrap_or_else(|| "unlimited".to_string())
        ),
        details: vec![if support.storage_opt_supported {
            format!(
                "Storage limit: {}",
                cfg.sandbox.storage_limit.as_deref().unwrap_or("unset")
            )
        } else {
            "Container storage limit: Not Applicable on current Docker storage driver".to_string()
        }],
        fix: None,
    });

    // 10. Network restrictions
    let expected_net = if cfg.mode.is_sandbox() {
        cfg.sandbox.network
    } else {
        NetworkMode::Bridge
    };
    let actual_none = sec.network_mode == "none";
    let net_matches = match expected_net {
        NetworkMode::Disabled | NetworkMode::ProxyOnly => actual_none,
        NetworkMode::Bridge if cfg.mode.is_sandbox() => sec.network_mode == "archboat-sandbox",
        NetworkMode::Bridge => !actual_none,
    };
    out.push(CheckResult {
        id: "sec_network".to_string(),
        name: "Network Isolation".to_string(),
        status: if net_matches {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        summary: format!(
            "Network mode '{}' (expected '{}')",
            sec.network_mode,
            expected_net.as_str()
        ),
        details: Vec::new(),
        fix: None,
    });

    // 11. Mounted sockets & devices disclosure
    let socket_mounts: Vec<String> = sec
        .mounts
        .iter()
        .filter(|m| {
            matches!(
                m.destination.as_str(),
                "/tmp/runtime/wayland-0" | "/tmp/.X11-unix" | "/tmp/xauth" | "/tmp/runtime/pulse-dir"
            ) || m.destination.starts_with("/tmp/.X11-unix/X")
        })
        .map(|m| format!("{} -> {} ({})", m.source, m.destination, if m.rw { "rw" } else { "ro" }))
        .collect();
    out.push(CheckResult {
        id: "sec_sockets".to_string(),
        name: "Desktop Sockets & Attack Surface".to_string(),
        status: CheckStatus::Pass,
        summary: format!(
            "{} desktop socket mount(s); Wayland/X11/PipeWire sockets increase host attack surface",
            socket_mounts.len()
        ),
        details: socket_mounts,
        fix: None,
    });

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{GpuVendor, SessionType};
    use std::path::PathBuf;
    use tempfile::tempdir;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn test_doctor_gpu_missing_toolkit_emits_warn_with_1a_fix() {
        let dri = vec![
            DriDevice {
                path: PathBuf::from("/dev/dri/card0"),
                gid: 985,
                pci_slot: Some("0000:01:00.0".to_string()),
                vendor: GpuVendor::Nvidia,
            },
            DriDevice {
                path: PathBuf::from("/dev/dri/card1"),
                gid: 985,
                pci_slot: Some("0000:00:02.0".to_string()),
                vendor: GpuVendor::Intel,
            },
        ];

        let res = evaluate_gpu_status(&dri, true, false, false);
        assert_eq!(res.status, CheckStatus::Warn);
        let fix = res.fix.expect("expected suggested fix when toolkit missing");
        assert!(fix.contains("nvidia-container-toolkit"));
        assert!(fix.contains("nvidia-ctk runtime configure"));
        assert!(res.summary.contains("Milestone 3") || res.details.iter().any(|d| d.contains("Milestone 3")));
    }

    #[test]
    fn test_doctor_disk_thresholds() {
        let fail = evaluate_disk_status(4 * GIB, 100 * GIB, "/");
        assert_eq!(fail.status, CheckStatus::Fail);
        assert!(fail.fix.is_some());

        let warn = evaluate_disk_status(10 * GIB, 100 * GIB, "/");
        assert_eq!(warn.status, CheckStatus::Warn);
        assert!(warn.fix.is_some());

        let pass = evaluate_disk_status(48 * GIB, 473 * GIB, "/");
        assert_eq!(pass.status, CheckStatus::Pass);
    }

    #[test]
    fn test_doctor_docker_no_socket_access_suggests_usermod() {
        let res = evaluate_docker_status(
            Some("Docker version 29.10.1"),
            false,
            Some("permission denied while trying to connect to the Docker daemon socket"),
            None,
        );
        assert_eq!(res.status, CheckStatus::Fail);
        let fix = res.fix.expect("expected usermod fix");
        assert!(fix.contains("usermod -aG docker"));
    }

    #[test]
    fn test_doctor_graphical_session_target_check() {
        let active = evaluate_graphical_session_status(Some(true));
        assert_eq!(active.status, CheckStatus::Pass);

        let inactive = evaluate_graphical_session_status(Some(false));
        assert_eq!(inactive.status, CheckStatus::Warn);
        assert!(inactive.fix.is_some());
    }

    #[test]
    fn test_doctor_detects_unlabeled_matching_resources() {
        let cfg = Config::default();
        let clean = check_unlabeled_archboat_resources(
            &cfg,
            ExistingResourceState::Absent,
            ExistingResourceState::Managed,
            ExistingResourceState::Absent,
        );
        assert_eq!(clean.status, CheckStatus::Pass);

        let unlabeled = check_unlabeled_archboat_resources(
            &cfg,
            ExistingResourceState::Unlabeled,
            ExistingResourceState::Absent,
            ExistingResourceState::Unlabeled,
        );
        assert_eq!(unlabeled.status, CheckStatus::Warn);
        assert!(unlabeled.details.iter().any(|d| d.contains("archboat-home")));
        assert!(unlabeled.fix.is_some());
    }

    #[test]
    fn test_doctor_display_accepts_unset_xauth_on_xwayland_without_xhost() {
        let sess = HostSession {
            session_type: SessionType::Wayland,
            desktop: Some("Hyprland".to_string()),
            runtime_dir: Some(PathBuf::from("/run/user/1000")),
            wayland_display: Some("wayland-1".to_string()),
            wayland_socket: Some(PathBuf::from("/run/user/1000/wayland-1")),
            wayland_socket_exists: true,
            display: Some(":1".to_string()),
            x11_socket: Some(PathBuf::from("/tmp/.X11-unix/X1")),
            x11_socket_exists: true,
            xauthority: None,
            pulse_socket: Some(PathBuf::from("/run/user/1000/pulse/native")),
            pulse_socket_exists: true,
            graphical_session_active: Some(true),
            dri_devices: Vec::new(),
        };
        let disp = evaluate_display_status(&sess);
        assert_eq!(disp.status, CheckStatus::Pass);
        assert!(!disp.summary.contains("xhost +"));
    }

    #[test]
    fn test_doctor_no_writes_verified() {
        let tmp = tempdir().unwrap();
        let cfg_root = tmp.path().join("cfg");
        let data_root = tmp.path().join("data");
        let paths = Paths::from_roots(&cfg_root, &data_root);

        let _report = run_checks(&paths);
        assert!(!paths.config_dir.exists());
        assert!(!paths.data_dir.exists());
    }

    #[test]
    fn test_security_checks_hardened_and_normal_modes() {
        let cfg = Config {
            mode: OperatingMode::Hardened,
            ..Default::default()
        };

        // Missing container -> NotApplicable
        let missing = evaluate_container_security_checks(
            &cfg,
            None,
            Some(Path::new("/home/akash")),
            HostSecuritySupport::default(),
        );
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].status, CheckStatus::NotApplicable);

        // Hardened container -> all Pass (ro_rootfs Pass, network none Pass, caps ALL Pass)
        let mut info = ContainerInspectInfo {
            id: "cid".to_string(),
            name: "archboat".to_string(),
            running: true,
            status: "running".to_string(),
            image_id: "img".to_string(),
            restart_policy: "no".to_string(),
            labels: Default::default(),
            security: crate::docker::ContainerSecurityInspect {
                user: "1000:1000".to_string(),
                privileged: false,
                cap_drop: vec!["ALL".to_string()],
                cap_add: Vec::new(),
                security_opt: vec!["no-new-privileges:true".to_string()],
                readonly_rootfs: true,
                network_mode: "none".to_string(),
                memory: 4 * 1024 * 1024 * 1024,
                nano_cpus: 2_000_000_000,
                pids_limit: Some(256),
                mounts: Vec::new(),
            },
        };
        let checks = evaluate_container_security_checks(
            &cfg,
            Some(&info),
            Some(Path::new("/home/akash")),
            HostSecuritySupport {
                seccomp_builtin: true,
                apparmor_available: false,
                storage_opt_supported: false,
            },
        );
        assert!(checks.iter().all(|c| c.status == CheckStatus::Pass));

        // Mounting docker.sock must Fail
        info.security.mounts.push(crate::docker::MountInspect {
            mount_type: "bind".to_string(),
            source: "/var/run/docker.sock".to_string(),
            destination: "/var/run/docker.sock".to_string(),
            rw: true,
        });
        let bad = evaluate_container_security_checks(
            &cfg,
            Some(&info),
            Some(Path::new("/home/akash")),
            HostSecuritySupport::default(),
        );
        assert_eq!(
            bad.iter().find(|c| c.id == "sec_docker_sock").unwrap().status,
            CheckStatus::Fail
        );
    }

    #[test]
    fn test_sec_host_home_excludes_archboat_runtime_mounts_but_flags_user_mounts() {
        let mut info = ContainerInspectInfo {
            id: "cid".to_string(),
            name: "archboat".to_string(),
            running: true,
            status: "running".to_string(),
            image_id: "img".to_string(),
            restart_policy: "no".to_string(),
            labels: Default::default(),
            security: crate::docker::ContainerSecurityInspect {
                mounts: vec![
                    crate::docker::MountInspect {
                        mount_type: "bind".to_string(),
                        source: "/home/akash/.local/share/archboat/desktop".to_string(),
                        destination: "/tmp/runtime/desktop".to_string(),
                        rw: true,
                    },
                    crate::docker::MountInspect {
                        mount_type: "bind".to_string(),
                        source: "/home/akash/.local/share/archboat/proxy".to_string(),
                        destination: "/tmp/runtime/proxy".to_string(),
                        rw: true,
                    },
                ],
                ..Default::default()
            },
        };

        let hardened_cfg = Config {
            mode: OperatingMode::Hardened,
            ..Default::default()
        };
        let normal_cfg = Config::default();

        for cfg in [&hardened_cfg, &normal_cfg] {
            let checks = evaluate_container_security_checks(
                cfg,
                Some(&info),
                Some(Path::new("/home/akash")),
                HostSecuritySupport::default(),
            );
            assert_eq!(
                checks.iter().find(|c| c.id == "sec_host_home").unwrap().status,
                CheckStatus::Pass
            );
        }

        // User host-home bind mount must still Fail in Hardened and Warn in Normal.
        info.security.mounts.push(crate::docker::MountInspect {
            mount_type: "bind".to_string(),
            source: "/home/akash/Documents".to_string(),
            destination: "/home/dev/Documents".to_string(),
            rw: true,
        });
        let hardened_checks = evaluate_container_security_checks(
            &hardened_cfg,
            Some(&info),
            Some(Path::new("/home/akash")),
            HostSecuritySupport::default(),
        );
        assert_eq!(
            hardened_checks
                .iter()
                .find(|c| c.id == "sec_host_home")
                .unwrap()
                .status,
            CheckStatus::Fail
        );

        let normal_checks = evaluate_container_security_checks(
            &normal_cfg,
            Some(&info),
            Some(Path::new("/home/akash")),
            HostSecuritySupport::default(),
        );
        assert_eq!(
            normal_checks
                .iter()
                .find(|c| c.id == "sec_host_home")
                .unwrap()
                .status,
            CheckStatus::Warn
        );
    }

    #[test]
    fn test_check_status_serializes_as_snake_case() {
        assert_eq!(serde_json::to_string(&CheckStatus::Pass).unwrap(), "\"pass\"");
        assert_eq!(serde_json::to_string(&CheckStatus::Warn).unwrap(), "\"warn\"");
        assert_eq!(serde_json::to_string(&CheckStatus::Fail).unwrap(), "\"fail\"");
        assert_eq!(
            serde_json::to_string(&CheckStatus::NotApplicable).unwrap(),
            "\"not_applicable\""
        );
    }
}
