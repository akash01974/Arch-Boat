use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::{Config, ValidatedFolder};
use crate::security::{validate_sandbox_config, HostSecuritySupport, NetworkMode, OperatingMode};
use crate::session::HostSession;
use crate::{ArchBoatError, Result};

pub const LABEL_MANAGED: &str = "archboat.managed";
pub const LABEL_ROLE: &str = "archboat.role";
pub const LABEL_INSTANCE: &str = "archboat.instance";
pub const LABEL_WAYLAND_SRC: &str = "archboat.wayland_src";
pub const LABEL_DRI_GIDS: &str = "archboat.dri_gids";
pub const LABEL_GPU_MODE: &str = "archboat.gpu_mode";
pub const LABEL_CONFIG_HASH: &str = "archboat.config_hash";
pub const LABEL_COMMIT_COUNT: &str = "archboat.commit_count";
pub const LABEL_CREATED_AT: &str = "archboat.created_at";
pub const LABEL_MODE: &str = "archboat.mode";
pub const LABEL_NETWORK: &str = "archboat.network";
pub const LABEL_SNAPSHOT_NAME: &str = "archboat.snapshot_name";

pub const MIN_FREE_AFTER_OP_BYTES: u64 = 10 * 1024 * 1024 * 1024;
pub const EST_IMAGE_BUILD_BYTES: u64 = 1_600 * 1024 * 1024;
pub const EST_COMMIT_BYTES: u64 = 128 * 1024 * 1024;

/// GPU runtime capability selected for container creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMode {
    Nvidia,
    IntelOnly,
}

impl GpuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GpuMode::Nvidia => "nvidia",
            GpuMode::IntelOnly => "intel-only",
        }
    }
}

/// Resource kind for label inspection and safe removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Container,
    Image,
    Volume,
}

impl ResourceKind {
    pub fn as_docker_subcmd(self) -> &'static str {
        match self {
            ResourceKind::Container => "container",
            ResourceKind::Image => "image",
            ResourceKind::Volume => "volume",
        }
    }
}

/// Options for building `docker run` arguments.
#[derive(Debug, Clone)]
pub struct RunSpec<'a> {
    pub config: &'a Config,
    pub image_ref: &'a str,
    pub role: &'a str,
    pub instance: &'a str,
    pub gpu_mode: GpuMode,
    pub commit_count: usize,
    pub config_hash: &'a str,
    pub wayland_symlink: Option<&'a Path>,
    pub xauth_dir: &'a Path,
    pub desktop_dir: Option<&'a Path>,
    pub session: &'a HostSession,
    pub validated_folders: &'a [ValidatedFolder],
    pub extra_env: &'a [(&'a str, &'a str)],
}

/// Options for building `docker exec` arguments.
#[derive(Debug, Clone)]
pub struct ExecSpec<'a> {
    pub container_name: &'a str,
    pub interactive_tty: bool,
    pub detached: bool,
    pub prime: bool,
    pub app_scale_percent: u16,
    pub session: &'a HostSession,
    pub has_xauth_file: bool,
    pub exec_user: Option<(u32, u32)>,
    pub command: &'a [String],
}

/// Parsed snapshot metadata from `docker images -a`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotImage {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub parent_id: String,
    pub created_at_epoch: i64,
    pub commit_count: usize,
    pub size_bytes: u64,
    pub labels: BTreeMap<String, String>,
}

/// Parsed mount entry from `docker inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct MountInspect {
    #[serde(rename = "Type", default)]
    pub mount_type: String,
    #[serde(rename = "Source", default)]
    pub source: String,
    #[serde(rename = "Destination", default)]
    pub destination: String,
    #[serde(rename = "RW", default)]
    pub rw: bool,
}

/// Security-relevant runtime fields parsed from `docker inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct ContainerSecurityInspect {
    pub user: String,
    pub privileged: bool,
    pub cap_drop: Vec<String>,
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub readonly_rootfs: bool,
    pub network_mode: String,
    pub memory: i64,
    pub nano_cpus: i64,
    pub pids_limit: Option<i64>,
    pub mounts: Vec<MountInspect>,
}

/// Parsed container inspect details needed by `status` and reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ContainerInspectInfo {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub status: String,
    pub image_id: String,
    pub restart_policy: String,
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub security: ContainerSecurityInspect,
}

fn validate_identifier(kind: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.starts_with('-')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/')))
    {
        return Err(ArchBoatError::Environment(format!(
            "Invalid {kind} '{value}'"
        )));
    }
    Ok(())
}

/// Render the `Dockerfile` adapted from `archboat.sh` with ArchBoat management labels.
pub fn render_dockerfile(
    uid: u32,
    gid: u32,
    role: &str,
    instance: &str,
    _hostname_safe: Option<&str>,
) -> String {
    format!(
        r#"FROM archlinux:latest
ARG UID={uid}
ARG GID={gid}
LABEL {LABEL_MANAGED}="true" {LABEL_ROLE}="{role}" {LABEL_INSTANCE}="{instance}" {LABEL_COMMIT_COUNT}="0"
RUN printf '%s\n' \
    'Server = https://mirrors.logal.dev/archlinux/$repo/os/$arch' \
    'Server = https://sg.arch.niranjan.co/$repo/os/$arch' \
    'Server = https://mirror.sahil.world/archlinux/$repo/os/$arch' \
    'Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch' \
    > /etc/pacman.d/mirrorlist \
 && sed -i 's/^ParallelDownloads.*/ParallelDownloads = 3/' /etc/pacman.conf \
 && pacman -Syu --noconfirm --needed base-devel git sudo socat dbus mesa vulkan-intel \
    intel-media-driver vulkan-icd-loader libpulse alsa-plugins alsa-utils \
    mesa-utils vulkan-tools noto-fonts xdg-utils \
 && pacman -Qq | sort > /etc/archboat-base-pkgs \
 && rm -rf /var/cache/pacman/pkg/*
RUN (getent group $GID >/dev/null || groupadd -g $GID dev) \
 && (id -u $UID >/dev/null 2>&1 || useradd -m -u $UID -g $GID -s /bin/bash dev) \
 && echo 'dev ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/dev \
 && echo 'Defaults env_keep += "http_proxy https_proxy HTTP_PROXY HTTPS_PROXY no_proxy NO_PROXY"' >> /etc/sudoers.d/dev \
 && chmod 0440 /etc/sudoers.d/dev \
 && install -d -m 700 -o $UID -g $GID /tmp/runtime
RUN printf '%s\n' '#!/bin/sh' \
    'exec env __NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia __VK_LAYER_NV_optimus=NVIDIA_only "$@"' \
    > /usr/local/bin/prime && chmod +x /usr/local/bin/prime
RUN ln -sf /usr/share/alsa/alsa.conf.d/99-pulseaudio-default.conf /etc/alsa/conf.d/99-pulseaudio-default.conf
RUN printf '%s\n' \
    'case "$PS1" in' \
    '  *"[archboat]"*) ;;' \
    '  *) PS1="[archboat] ${{PS1:-\\u@\\h:\\w\\$ }}" ;;' \
    'esac' \
    | tee -a /etc/bash.bashrc /etc/skel/.bashrc >/dev/null
ENV XDG_RUNTIME_DIR=/tmp/runtime
USER dev
WORKDIR /home/dev
CMD ["sleep", "infinity"]
"#
    )
}

/// Render a fast offline-capable Dockerfile for isolated lifecycle integration tests.
pub fn render_minimal_test_dockerfile(uid: u32, gid: u32, role: &str, instance: &str) -> String {
    format!(
        r#"FROM archlinux:latest
ARG UID={uid}
ARG GID={gid}
LABEL {LABEL_MANAGED}="true" {LABEL_ROLE}="{role}" {LABEL_INSTANCE}="{instance}" {LABEL_COMMIT_COUNT}="0"
RUN (getent group $GID >/dev/null || groupadd -g $GID dev) \
 && (id -u $UID >/dev/null 2>&1 || useradd -m -u $UID -g $GID -s /bin/bash dev) \
 && install -d -m 700 -o $UID -g $GID /tmp/runtime
ENV XDG_RUNTIME_DIR=/tmp/runtime
USER dev
WORKDIR /home/dev
CMD ["sleep", "infinity"]
"#
    )
}

/// Collect sorted unique GIDs for `/dev/dri/*` nodes.
pub fn sorted_dri_gids(session: &HostSession) -> Vec<u32> {
    let set: BTreeSet<u32> = session.dri_devices.iter().map(|d| d.gid).collect();
    set.into_iter().collect()
}

fn needs_render_node(cfg: &Config) -> bool {
    cfg.mode == OperatingMode::Isolated
        && cfg.desktop.enabled
        && cfg.desktop.render_node
        && cfg.desktop.wm.trim().eq_ignore_ascii_case("hyprland")
}

/// Compute a stable config/mount/DRI fingerprint to detect when container recreation is required.
pub fn compute_config_hash(
    cfg: &Config,
    gpu_mode: GpuMode,
    dri_gids: &[u32],
    has_wayland: bool,
    x11_socket: Option<&Path>,
    has_pulse: bool,
    validated_folders: &[ValidatedFolder],
) -> String {
    let mut hasher = Sha256::new();
    let effective_cpus = if cfg.mode.is_sandbox() {
        cfg.sandbox.cpus
    } else {
        cfg.cpus
    };
    let effective_mem = if cfg.mode.is_sandbox() {
        cfg.sandbox.memory_limit.as_str()
    } else {
        cfg.memory_limit.as_str()
    };
    let cpus_str = effective_cpus
        .map(|c| format!("{c:.3}"))
        .unwrap_or_else(|| "all".to_string());
    let gids_str: Vec<String> = dri_gids.iter().map(u32::to_string).collect();
    hasher.update(
        format!(
            "vol={};mem={};shm={};cpus={};gpu={};gids={};wl={};x11={};pulse={};",
            cfg.home_volume,
            effective_mem,
            cfg.shm_size,
            cpus_str,
            gpu_mode.as_str(),
            gids_str.join(","),
            has_wayland,
            x11_socket.is_some(),
            has_pulse
        )
        .as_bytes(),
    );
    if cfg.mode.is_sandbox() {
        hasher.update(
            format!(
                "mode={};net={};ro={};pids={};drop={};caps={};nnp={};sec={};aa={};sto={};wl_a={};x11_a={};aud_a={};gpu_a={};",
                cfg.mode.as_str(), cfg.sandbox.network.as_str(),
                cfg.sandbox.read_only_rootfs,
                cfg.sandbox.pids_limit,
                cfg.sandbox.drop_all_caps,
                cfg.sandbox.add_caps.join(","),
                cfg.sandbox.no_new_privileges,
                cfg.sandbox.seccomp_profile,
                cfg.sandbox.apparmor_profile.as_deref().unwrap_or("none"),
                cfg.sandbox.storage_limit.as_deref().unwrap_or("none"),
                cfg.sandbox.allow_wayland,
                cfg.sandbox.allow_x11,
                cfg.sandbox.allow_audio,
                cfg.sandbox.allow_gpu,
            )
            .as_bytes(),
        );
    } else {
        for folder in validated_folders {
            hasher.update(
                format!(
                    "mount={}:{}:{};",
                    folder.host_path.display(),
                    folder.container_path.display(),
                    folder.read_only
                )
                .as_bytes(),
            );
        }
    }
    // Single-file binds must be recreated if the host display number changes.
    // The extra marker also migrates legacy directory mounts on the next start.
    if let Some(socket) = x11_socket {
        hasher.update(format!("x11-socket={};", socket.display()).as_bytes());
    }
    if cfg.mode == OperatingMode::Hardened && cfg.sandbox.read_only_rootfs {
        hasher.update(b"private-machine-id=1;");
    }
    if needs_render_node(cfg) {
        hasher.update(b"renderD128=1;");
    }
    if cfg.desktop.enabled {
        hasher.update(b"desktop=1;");
    }
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Build safe argument list for `docker run -d ...` (zero shell concatenation, no prune/privileged).
pub fn build_run_args(spec: &RunSpec<'_>, hostname: &str) -> Result<Vec<String>> {
    build_run_args_with_security(spec, hostname, HostSecuritySupport::default())
}

/// Build safe argument list for `docker run -d ...` using detected host security capabilities.
pub fn build_run_args_with_security(
    spec: &RunSpec<'_>,
    hostname: &str,
    security_support: HostSecuritySupport,
) -> Result<Vec<String>> {
    validate_identifier("container_name", &spec.config.container_name)?;
    validate_identifier("home_volume", &spec.config.home_volume)?;
    validate_identifier("image_ref", spec.image_ref)?;

    let hardened = spec.config.mode.is_sandbox();
    let isolated = spec.config.mode == OperatingMode::Isolated;
    if hardened {
        validate_sandbox_config(&spec.config.sandbox)?;
    }

    let mem_limit = crate::config::normalize_memory_limit(if hardened {
        &spec.config.sandbox.memory_limit
    } else {
        &spec.config.memory_limit
    });
    let shm_size = crate::config::normalize_memory_limit(&spec.config.shm_size);
    validate_identifier("memory_limit", &mem_limit)?;
    validate_identifier("shm_size", &shm_size)?;
    let cpus = if hardened {
        spec.config.sandbox.cpus
    } else {
        spec.config.cpus
    };

    let dri_gids = sorted_dri_gids(spec.session);
    let dri_gids_csv: Vec<String> = dri_gids.iter().map(u32::to_string).collect();
    let wayland_src = spec
        .wayland_symlink
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "none".to_string());

    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--name".to_string(),
        spec.config.container_name.clone(),
        "--hostname".to_string(),
        hostname.to_string(),
        "--init".to_string(),
        "--restart".to_string(),
        "no".to_string(),
        "--memory".to_string(),
        mem_limit,
        "--shm-size".to_string(),
        shm_size,
    ];

    if let Some(cpus_val) = cpus {
        args.push("--cpus".to_string());
        args.push(format!("{cpus_val}"));
    }

    let (uid, gid) = current_uid_gid();
    // Retry short DNS outages on bridged networks without changing the upstream resolver.
    if !hardened || spec.config.sandbox.network == NetworkMode::Bridge {
        args.extend(["--dns-option".into(), "timeout:2".into(), "--dns-option".into(), "attempts:5".into()]);
    }
    if hardened {
        let sb = &spec.config.sandbox;
        args.push("--user".to_string());
        args.push(format!("{uid}:{gid}"));
        args.push("--pids-limit".to_string());
        args.push(sb.pids_limit.to_string());
        if !isolated && sb.drop_all_caps {
            args.push("--cap-drop".to_string());
            args.push("ALL".to_string());
        }
        for cap in sb.add_caps.iter().filter(|_| !isolated) {
            args.push("--cap-add".to_string());
            args.push(cap.clone());
        }
        if !isolated && sb.no_new_privileges {
            args.push("--security-opt".to_string());
            args.push("no-new-privileges:true".to_string());
        }
        if sb.seccomp_profile != "builtin" {
            args.push("--security-opt".to_string());
            args.push(format!("seccomp={}", sb.seccomp_profile));
        }
        if security_support.apparmor_available {
            if let Some(aa) = &sb.apparmor_profile {
                args.push("--security-opt".to_string());
                args.push(format!("apparmor={aa}"));
            }
        }
        args.push("--network".into());
        args.push(if sb.network == NetworkMode::Bridge { "archboat-sandbox" } else { "none" }.into());
        if sb.network == NetworkMode::ProxyOnly {
            let dir = spec.xauth_dir.with_file_name("proxy");
            args.extend(["-v".into(), format!("{}:/tmp/runtime/proxy:ro", dir.display())]);
        }
        if let Some(storage) = &sb.storage_limit {
            if security_support.storage_opt_supported {
                args.push("--storage-opt".to_string());
                args.push(format!("size={storage}"));
            }
        }
        if !isolated && sb.read_only_rootfs {
            args.push("--read-only".to_string());
            let id = spec.xauth_dir.with_file_name("machine-id");
            args.extend(["-v".into(), format!("{}:/etc/machine-id:ro", id.display())]);
            for tmpfs_spec in [
                "/tmp:rw,nosuid,nodev".to_string(),
                "/var/tmp:rw,nosuid,nodev".to_string(),
                "/run:rw,nosuid,nodev".to_string(),
                format!("/tmp/runtime:rw,nosuid,nodev,uid={uid},gid={gid},mode=0700"),
            ] {
                args.push("--tmpfs".to_string());
                args.push(tmpfs_spec);
            }
        }
    }

    if isolated || !hardened || !spec.config.sandbox.read_only_rootfs {
        args.extend(["--tmpfs".into(), "/tmp:rw,nosuid,nodev,mode=1777".into(), "--tmpfs".into(), format!("/tmp/runtime:rw,nosuid,nodev,uid={uid},gid={gid},mode=0700")]);
    }
    // Explicitly clear inherited snapshot proxy settings when leaving proxy mode.
    let proxy = hardened && spec.config.sandbox.network == NetworkMode::ProxyOnly;
    for key in ["HTTP_PROXY","HTTPS_PROXY","http_proxy","https_proxy","NO_PROXY","no_proxy"] {
        let value = if !proxy { "" } else if key.eq_ignore_ascii_case("no_proxy") { "localhost,127.0.0.1" } else { crate::sandbox_proxy::CONTAINER_PROXY_URL };
        args.extend(["-e".into(),format!("{key}={value}")]);
    }
    if needs_render_node(spec.config) {
        args.extend(["--device".into(), "/dev/dri/renderD128:/dev/dri/renderD128:rw".into()]);
    }
    let allow_gpu = !hardened || !isolated && spec.config.sandbox.allow_gpu;
    let allow_wayland = !hardened || !isolated && spec.config.sandbox.allow_wayland;
    let allow_x11 = !hardened || !isolated && spec.config.sandbox.allow_x11;
    let allow_audio = !hardened || !isolated && spec.config.sandbox.allow_audio;

    if allow_gpu && spec.gpu_mode == GpuMode::Nvidia {
        args.push("--gpus".to_string());
        args.push("all".to_string());
        args.push("-e".to_string());
        args.push("NVIDIA_DRIVER_CAPABILITIES=all".to_string());
    }

    if allow_gpu && (Path::new("/dev/dri").exists() || !spec.session.dri_devices.is_empty()) {
        args.push("--device".to_string());
        args.push("/dev/dri".to_string());
    }
    if allow_gpu {
        for gid in &dri_gids {
            args.push("--group-add".to_string());
            args.push(gid.to_string());
        }
    }

    args.push("-v".to_string());
    args.push(format!("{}:/home/dev", spec.config.home_volume));
    args.push("-e".to_string());
    args.push("XDG_RUNTIME_DIR=/tmp/runtime".to_string());

    if allow_wayland {
        if let (Some(wl_link), true) = (spec.wayland_symlink, spec.session.wayland_socket_exists) {
            args.push("-v".to_string());
            args.push(format!("{}:/tmp/runtime/wayland-0", wl_link.display()));
            args.push("-e".to_string());
            args.push("WAYLAND_DISPLAY=wayland-0".to_string());
        }
    }

    if let Some(socket) = spec.session.x11_mount().filter(|_| allow_x11) {
        // Never share the directory where the private X server creates X99.
        // --mount fails closed if Xwayland disappears during docker run.
        let socket = socket.display();
        args.push("--mount".into());
        args.push(format!("type=bind,src={socket},dst={socket},readonly"));
        args.push("-v".to_string());
        args.push(format!("{}:/tmp/xauth:ro", spec.xauth_dir.display()));
    }

    if allow_audio && spec.session.pulse_socket_exists {
        if let Some(pulse_dir) = spec.session.pulse_socket.as_ref().and_then(|p| p.parent()) {
            args.push("-v".to_string());
            args.push(format!("{}:/tmp/runtime/pulse-dir", pulse_dir.display()));
            args.push("-e".to_string());
            args.push("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native".to_string());
        }
    }

    if spec.config.desktop.enabled {
        if let Some(desktop_dir) = spec.desktop_dir {
            args.push("-v".to_string());
            args.push(format!("{}:/tmp/runtime/desktop", desktop_dir.display()));
        }
    }

    // Hardened mode keeps host filesystem inaccessible by never mounting shared_folders.
    if !hardened {
        for folder in spec.validated_folders {
            let mut mount = format!(
                "{}:{}",
                folder.host_path.display(),
                folder.container_path.display()
            );
            if folder.read_only {
                mount.push_str(":ro");
            }
            args.push("-v".to_string());
            args.push(mount);
        }
    }

    for (k, v) in spec.extra_env {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    let net_label = if hardened {
        spec.config.sandbox.network.as_str()
    } else {
        NetworkMode::Bridge.as_str()
    };
    for (k, v) in [
        (LABEL_MANAGED, "true".to_string()),
        (LABEL_ROLE, spec.role.to_string()),
        (LABEL_INSTANCE, spec.instance.to_string()),
        (LABEL_WAYLAND_SRC, wayland_src),
        (LABEL_DRI_GIDS, dri_gids_csv.join(",")),
        (LABEL_GPU_MODE, spec.gpu_mode.as_str().to_string()),
        (LABEL_CONFIG_HASH, spec.config_hash.to_string()),
        (LABEL_COMMIT_COUNT, spec.commit_count.to_string()),
        (LABEL_MODE, spec.config.mode.as_str().to_string()),
        (LABEL_NETWORK, net_label.to_string()),
    ] {
        args.push("--label".to_string());
        args.push(format!("{k}={v}"));
    }

    args.push(spec.image_ref.to_string());
    Ok(args)
}

/// Build safe argument list for `docker exec ...` shared by `enter`, `exec`, and `launch`.
pub fn build_exec_args(spec: &ExecSpec<'_>) -> Result<Vec<String>> {
    validate_identifier("container_name", spec.container_name)?;
    if spec.command.is_empty() {
        return Err(ArchBoatError::Environment(
            "exec command must not be empty".to_string(),
        ));
    }

    let mut args = vec!["exec".to_string()];
    if let Some((uid, gid)) = spec.exec_user {
        args.push("--user".to_string());
        args.push(format!("{uid}:{gid}"));
    }
    if spec.detached {
        args.push("-d".to_string());
    }
    if spec.interactive_tty {
        args.push("-it".to_string());
        args.push("-e".to_string());
        args.push(
            "PROMPT_COMMAND=case \"$PS1\" in *\"[archboat]\"*) ;; *) PS1=\"[archboat] ${PS1:-\\\\u@\\\\h:\\\\w\\\\$ }\" ;; esac"
                .to_string(),
        );
    }

    args.push("-e".to_string());
    args.push("XDG_RUNTIME_DIR=/tmp/runtime".to_string());

    if spec.session.wayland_socket_exists {
        args.push("-e".to_string());
        args.push("WAYLAND_DISPLAY=wayland-0".to_string());
    }

    if let Some(display) = &spec.session.display {
        if !display.chars().any(char::is_control) {
            args.push("-e".to_string());
            args.push(format!("DISPLAY={display}"));
        }
    }

    if spec.has_xauth_file {
        args.push("-e".to_string());
        args.push("XAUTHORITY=/tmp/xauth/auth".to_string());
    }

    if spec.session.pulse_socket_exists {
        args.push("-e".to_string());
        args.push("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native".to_string());
    }

    if spec.app_scale_percent != 0 && spec.app_scale_percent != 100 {
        let factor = crate::config::format_scale_factor(crate::config::normalize_app_scale(spec.app_scale_percent));
        for var in ["GDK_DPI_SCALE", "QT_SCALE_FACTOR", "ELM_SCALE"] {
            args.push("-e".to_string());
            args.push(format!("{var}={factor}"));
        }
    }

    args.push(spec.container_name.to_string());

    if spec.prime {
        args.push("/usr/local/bin/prime".to_string());
    }
    args.extend(spec.command.iter().cloned());
    Ok(args)
}

/// Verify labels parsed from `docker inspect` before modifying or deleting a resource.
pub fn assert_managed_labels(
    kind: ResourceKind,
    name: &str,
    labels: &BTreeMap<String, String>,
    required_instance: Option<&str>,
    require_test_role: bool,
) -> Result<()> {
    let managed = labels.get(LABEL_MANAGED).map(String::as_str) == Some("true");
    if !managed {
        return Err(ArchBoatError::UnmanagedResource {
            kind: kind.as_docker_subcmd().to_string(),
            name: name.to_string(),
            reason: "missing archboat.managed=true label".to_string(),
        });
    }
    if let Some(expected_inst) = required_instance {
        if labels.get(LABEL_INSTANCE).map(String::as_str) != Some(expected_inst) {
            return Err(ArchBoatError::UnmanagedResource {
                kind: kind.as_docker_subcmd().to_string(),
                name: name.to_string(),
                reason: format!("archboat.instance does not match '{expected_inst}'"),
            });
        }
    }
    if require_test_role {
        let role = labels.get(LABEL_ROLE).map(String::as_str).unwrap_or("");
        if !role.starts_with("test") {
            return Err(ArchBoatError::UnmanagedResource {
                kind: kind.as_docker_subcmd().to_string(),
                name: name.to_string(),
                reason: format!("expected test role label, found '{role}'"),
            });
        }
    }
    Ok(())
}

/// Probe host `statvfs` `(available_bytes, total_bytes)` for `path` (walking up parents if needed).
pub fn probe_statvfs(path: &Path) -> Option<(u64, u64)> {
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

/// Probe host `statvfs` available bytes for `path` (walking up parents if unreadable).
pub fn probe_avail_bytes(path: &Path) -> Option<u64> {
    probe_statvfs(path).map(|(avail, _)| avail)
}

pub fn evaluate_disk_gate(avail_bytes: u64, estimated_delta_bytes: u64) -> Result<u64> {
    let projected = avail_bytes.saturating_sub(estimated_delta_bytes);
    if avail_bytes < MIN_FREE_AFTER_OP_BYTES || projected < MIN_FREE_AFTER_OP_BYTES {
        return Err(ArchBoatError::InsufficientDiskSpace {
            avail_gib: avail_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            projected_gib: projected as f64 / (1024.0 * 1024.0 * 1024.0),
        });
    }
    Ok(projected)
}

/// Enforce the 10 GiB post-operation free-space gate before pulls/builds/commits.
pub fn check_free_disk_gate(path: &Path, estimated_delta_bytes: u64) -> Result<u64> {
    let avail = probe_avail_bytes(path).ok_or_else(|| {
        ArchBoatError::Environment(format!(
            "Could not check free disk space at {}",
            path.display()
        ))
    })?;
    evaluate_disk_gate(avail, estimated_delta_bytes)
}

/// Thin wrapper around `std::process::Command::new("docker")` prohibiting `prune`.
pub struct DockerCli;

impl DockerCli {
    fn reject_prune(args: &[String]) -> Result<()> {
        if args.iter().any(|a| a == "prune") {
            return Err(ArchBoatError::Environment(
                "docker prune commands are strictly forbidden by ArchBoat policy".to_string(),
            ));
        }
        Ok(())
    }

    pub fn run_capture(args: &[String]) -> Result<String> {
        Self::reject_prune(args)?;
        let out = Command::new("docker")
            .args(args)
            .output()
            .map_err(|source| ArchBoatError::Io {
                path: PathBuf::from("docker"),
                source,
            })?;
        if !out.status.success() {
            return Err(ArchBoatError::DockerCommand {
                command: format!("docker {}", args.join(" ")),
                message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn run_streaming_build(
        args: &[String],
        dockerfile: &str,
        progress: Option<&(dyn Fn(String) + Sync)>,
    ) -> Result<()> {
        use std::io::{BufRead, BufReader};
        let output = || if progress.is_some() { Stdio::piped() } else { Stdio::inherit() };
        Self::reject_prune(args)?;
        let mut child = Command::new("docker")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(output())
            .stderr(output())
            .spawn()
            .map_err(|source| ArchBoatError::Io {
                path: PathBuf::from("docker"),
                source,
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(dockerfile.as_bytes())
                .map_err(|source| ArchBoatError::Io {
                    path: PathBuf::from("docker-build-stdin"),
                    source,
                })?;
        }
        let status = std::thread::scope(|scope| {
            if let Some(notify) = progress {
                let drain = move |stream: Box<dyn std::io::Read + Send>| {
                    for line in BufReader::new(stream).split(b'\n').map_while(std::result::Result::ok) {
                        let text = String::from_utf8_lossy(&line);
                        if !text.trim().is_empty() {
                            notify(text.trim().chars().take(512).collect());
                        }
                    }
                };
                if let Some(stdout) = child.stdout.take() {
                    scope.spawn(move || drain(Box::new(stdout)));
                }
                if let Some(stderr) = child.stderr.take() {
                    scope.spawn(move || drain(Box::new(stderr)));
                }
            }
            child.wait()
        }).map_err(|source| ArchBoatError::Io {
            path: PathBuf::from("docker"),
            source,
        })?;
        if !status.success() {
            return Err(ArchBoatError::DockerCommand {
                command: format!("docker {}", args.join(" ")),
                message: format!("docker build exited with {status}"),
            });
        }
        Ok(())
    }

    pub fn run_inherit(args: &[String]) -> Result<i32> {
        Self::reject_prune(args)?;
        let status = Command::new("docker")
            .args(args)
            .status()
            .map_err(|source| ArchBoatError::Io {
                path: PathBuf::from("docker"),
                source,
            })?;
        Ok(status.code().unwrap_or(1))
    }
}

#[derive(Debug, Deserialize)]
struct RawContainerInspect {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Image")]
    image: String,
    #[serde(rename = "State")]
    state: RawContainerState,
    #[serde(rename = "HostConfig")]
    host_config: RawHostConfig,
    #[serde(rename = "Config")]
    config: RawContainerConfig,
    #[serde(rename = "Mounts", default)]
    mounts: Vec<MountInspect>,
}

#[derive(Debug, Deserialize)]
struct RawContainerState {
    #[serde(rename = "Running")]
    running: bool,
    #[serde(rename = "Status")]
    status: String,
}

#[derive(Debug, Deserialize)]
struct RawHostConfig {
    #[serde(rename = "RestartPolicy")]
    restart_policy: RawRestartPolicy,
    #[serde(rename = "Privileged", default)]
    privileged: bool,
    #[serde(rename = "CapDrop", default)]
    cap_drop: Option<Vec<String>>,
    #[serde(rename = "CapAdd", default)]
    cap_add: Option<Vec<String>>,
    #[serde(rename = "SecurityOpt", default)]
    security_opt: Option<Vec<String>>,
    #[serde(rename = "ReadonlyRootfs", default)]
    readonly_rootfs: bool,
    #[serde(rename = "NetworkMode", default)]
    network_mode: String,
    #[serde(rename = "Memory", default)]
    memory: i64,
    #[serde(rename = "NanoCpus", default)]
    nano_cpus: i64,
    #[serde(rename = "PidsLimit", default)]
    pids_limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawRestartPolicy {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawContainerConfig {
    #[serde(rename = "User", default)]
    user: String,
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct RawImageInspect {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "RepoTags")]
    repo_tags: Option<Vec<String>>,
    #[serde(rename = "Parent")]
    parent: Option<String>,
    #[serde(rename = "Size", default)]
    size: u64,
    #[serde(rename = "Config")]
    config: Option<RawContainerConfig>,
    #[serde(rename = "RootFS")]
    root_fs: Option<RawRootFs>,
}

#[derive(Debug, Deserialize)]
struct RawRootFs {
    #[serde(rename = "Layers")]
    layers: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct RawVolumeInspect {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

fn docker_inspect_json(kind: ResourceKind, name: &str) -> Result<Option<String>> {
    let args = vec![
        kind.as_docker_subcmd().to_string(),
        "inspect".to_string(),
        name.to_string(),
    ];
    let out = Command::new("docker")
        .args(&args)
        .output()
        .map_err(|source| ArchBoatError::Io {
            path: PathBuf::from("docker"),
            source,
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.to_ascii_lowercase().contains("no such") {
            return Ok(None);
        }
        return Err(ArchBoatError::DockerCommand {
            command: format!("docker {} inspect {name}", kind.as_docker_subcmd()),
            message: stderr.trim().to_string(),
        });
    }
    Ok(Some(String::from_utf8_lossy(&out.stdout).to_string()))
}

pub fn inspect_container(name: &str) -> Result<Option<ContainerInspectInfo>> {
    let Some(json) = docker_inspect_json(ResourceKind::Container, name)? else {
        return Ok(None);
    };
    let mut arr: Vec<RawContainerInspect> =
        serde_json::from_str(&json).map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    let Some(item) = arr.pop() else {
        return Ok(None);
    };
    Ok(Some(ContainerInspectInfo {
        id: item.id,
        name: item.name.trim_start_matches('/').to_string(),
        running: item.state.running,
        status: item.state.status,
        image_id: item.image,
        restart_policy: item.host_config.restart_policy.name,
        labels: item.config.labels.unwrap_or_default(),
        security: ContainerSecurityInspect {
            user: item.config.user,
            privileged: item.host_config.privileged,
            cap_drop: item.host_config.cap_drop.unwrap_or_default(),
            cap_add: item.host_config.cap_add.unwrap_or_default(),
            security_opt: item.host_config.security_opt.unwrap_or_default(),
            readonly_rootfs: item.host_config.readonly_rootfs,
            network_mode: item.host_config.network_mode,
            memory: item.host_config.memory,
            nano_cpus: item.host_config.nano_cpus,
            pids_limit: item.host_config.pids_limit,
            mounts: item.mounts,
        },
    }))
}

/// Summary returned by [`inspect_image`]: `(image_id, labels, layer_count)`.
pub type ImageInspectTuple = (String, BTreeMap<String, String>, usize);

pub fn inspect_image(image_ref: &str) -> Result<Option<ImageInspectTuple>> {
    let Some(json) = docker_inspect_json(ResourceKind::Image, image_ref)? else {
        return Ok(None);
    };
    let mut arr: Vec<RawImageInspect> =
        serde_json::from_str(&json).map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    let Some(item) = arr.pop() else {
        return Ok(None);
    };
    let labels = item.config.and_then(|c| c.labels).unwrap_or_default();
    let layers = item.root_fs.and_then(|r| r.layers).map(|l| l.len()).unwrap_or(0);
    Ok(Some((item.id, labels, layers)))
}

pub fn inspect_volume_labels(vol_name: &str) -> Result<Option<BTreeMap<String, String>>> {
    let Some(json) = docker_inspect_json(ResourceKind::Volume, vol_name)? else {
        return Ok(None);
    };
    let mut arr: Vec<RawVolumeInspect> =
        serde_json::from_str(&json).map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    let Some(item) = arr.pop() else {
        return Ok(None);
    };
    Ok(Some(item.labels.unwrap_or_default()))
}

pub fn is_nvidia_runtime_registered() -> bool {
    let args = vec![
        "info".to_string(),
        "--format".to_string(),
        "{{range $k, $v := .Runtimes}}{{$k}},{{end}}".to_string(),
    ];
    DockerCli::run_capture(&args)
        .map(|s| s.split(',').any(|r| r.trim() == "nvidia"))
        .unwrap_or(false)
}

pub fn detect_gpu_mode() -> GpuMode {
    if is_nvidia_runtime_registered()
        && (Path::new("/dev/nvidia0").exists() || Path::new("/dev/nvidiactl").exists())
    {
        GpuMode::Nvidia
    } else {
        GpuMode::IntelOnly
    }
}

pub fn docker_root_dir() -> PathBuf {
    DockerCli::run_capture(&[
        "info".to_string(),
        "--format".to_string(),
        "{{.DockerRootDir}}".to_string(),
    ])
    .map(|s| PathBuf::from(s.trim()))
    .ok()
    .filter(|p| !p.as_os_str().is_empty())
    .unwrap_or_else(|| PathBuf::from("/"))
}

/// Ensure no unlabeled pre-existing container, image, or volume collides with configured names.
pub fn ensure_no_unlabeled_collisions(
    cfg: &Config,
    check_image: bool,
    check_volume: bool,
) -> Result<()> {
    if let Some(c) = inspect_container(&cfg.container_name)? {
        if c.labels.get(LABEL_MANAGED).map(String::as_str) != Some("true") {
            return Err(ArchBoatError::UnmanagedResource {
                kind: "container".to_string(),
                name: cfg.container_name.clone(),
                reason: "already exists without archboat.managed=true; inspect/remove manually or pick another container_name".to_string(),
            });
        }
    }
    if check_image {
        if let Some((_, labels, _)) = inspect_image(&cfg.image_name)? {
            if labels.get(LABEL_MANAGED).map(String::as_str) != Some("true") {
                return Err(ArchBoatError::UnmanagedResource {
                    kind: "image".to_string(),
                    name: cfg.image_name.clone(),
                    reason: "already exists without archboat.managed=true; inspect/remove manually or pick another image_name".to_string(),
                });
            }
        }
    }
    if check_volume {
        if let Some(labels) = inspect_volume_labels(&cfg.home_volume)? {
            if labels.get(LABEL_MANAGED).map(String::as_str) != Some("true") {
                return Err(ArchBoatError::UnmanagedResource {
                    kind: "volume".to_string(),
                    name: cfg.home_volume.clone(),
                    reason: "already exists without archboat.managed=true; ArchBoat refuses to overwrite or delete unlabeled volumes".to_string(),
                });
            }
        }
    }
    Ok(())
}

pub fn remove_managed_container(
    name: &str,
    expected_instance: Option<&str>,
    require_test_role: bool,
) -> Result<()> {
    let Some(info) = inspect_container(name)? else {
        return Ok(());
    };
    assert_managed_labels(
        ResourceKind::Container,
        name,
        &info.labels,
        expected_instance,
        require_test_role,
    )?;
    DockerCli::run_capture(&["rm".to_string(), "-f".to_string(), name.to_string()])?;
    Ok(())
}

pub fn remove_managed_image(
    image_ref: &str,
    expected_instance: Option<&str>,
    require_test_role: bool,
) -> Result<()> {
    let Some((_, labels, _)) = inspect_image(image_ref)? else {
        return Ok(());
    };
    assert_managed_labels(
        ResourceKind::Image,
        image_ref,
        &labels,
        expected_instance,
        require_test_role,
    )?;
    DockerCli::run_capture(&["rmi".to_string(), image_ref.to_string()])?;
    Ok(())
}

pub fn remove_managed_volume(
    vol_name: &str,
    expected_instance: Option<&str>,
    require_test_role: bool,
) -> Result<()> {
    let Some(labels) = inspect_volume_labels(vol_name)? else {
        return Ok(());
    };
    assert_managed_labels(
        ResourceKind::Volume,
        vol_name,
        &labels,
        expected_instance,
        require_test_role,
    )?;
    DockerCli::run_capture(&[
        "volume".to_string(),
        "rm".to_string(),
        vol_name.to_string(),
    ])?;
    Ok(())
}

/// Parse a batched `docker image inspect <id1> <id2> ...` JSON array into [`SnapshotImage`]s.
pub(crate) fn parse_snapshot_images_json(json: &str) -> Result<Vec<SnapshotImage>> {
    let arr: Vec<RawImageInspect> =
        serde_json::from_str(json).map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    let mut snapshots = Vec::with_capacity(arr.len());
    for item in arr {
        let labels = item.config.and_then(|c| c.labels).unwrap_or_default();
        let created_at_epoch = labels
            .get(LABEL_CREATED_AT)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let commit_count = labels
            .get(LABEL_COMMIT_COUNT)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        snapshots.push(SnapshotImage {
            id: item.id,
            repo_tags: item.repo_tags.unwrap_or_default(),
            parent_id: item.parent.unwrap_or_default(),
            created_at_epoch,
            commit_count,
            size_bytes: item.size,
            labels,
        });
    }
    Ok(snapshots)
}

/// List all snapshot images (including `<none>:<none>` intermediate ones) matching ALL three labels.
pub fn list_managed_snapshots(instance: &str, role: &str) -> Result<Vec<SnapshotImage>> {
    let raw_ids = DockerCli::run_capture(&[
        "images".to_string(),
        "-a".to_string(),
        "--no-trunc".to_string(),
        "--filter".to_string(),
        format!("label={LABEL_MANAGED}=true"),
        "--filter".to_string(),
        format!("label={LABEL_ROLE}={role}"),
        "--filter".to_string(),
        format!("label={LABEL_INSTANCE}={instance}"),
        "--format".to_string(),
        "{{.ID}}".to_string(),
    ])?;

    let mut seen = BTreeSet::new();
    let mut ids = Vec::new();
    for line in raw_ids.lines() {
        let id = line.trim();
        if !id.is_empty() && seen.insert(id.to_string()) {
            ids.push(id.to_string());
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut args = Vec::with_capacity(ids.len() + 2);
    args.push("image".to_string());
    args.push("inspect".to_string());
    args.extend(ids);
    let json = DockerCli::run_capture(&args)?;
    parse_snapshot_images_json(&json)
}

pub fn host_uname_node() -> String {
    Command::new("uname")
        .arg("-n")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "archboat".to_string())
}

pub fn current_uid_gid() -> (u32, u32) {
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    (uid, gid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SharedFolder;
    use crate::session::{DriDevice, GpuVendor, SessionType};

    fn sample_session() -> HostSession {
        HostSession {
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
            dri_devices: vec![
                DriDevice {
                    path: PathBuf::from("/dev/dri/card1"),
                    gid: 983,
                    pci_slot: Some("0000:00:02.0".to_string()),
                    vendor: GpuVendor::Intel,
                },
                DriDevice {
                    path: PathBuf::from("/dev/dri/renderD128"),
                    gid: 987,
                    pci_slot: Some("0000:00:02.0".to_string()),
                    vendor: GpuVendor::Intel,
                },
            ],
        }
    }

    #[test]
    fn test_run_args_match_security_and_performance_rules() {
        let cfg = Config::default();
        let sess = sample_session();
        let wl_link = PathBuf::from("/home/akash/.local/share/archboat/wayland-sock");
        let xauth_dir = PathBuf::from("/home/akash/.local/share/archboat/x");
        let spec = RunSpec {
            config: &cfg,
            image_ref: "archboat:latest",
            role: "runtime",
            instance: "archboat",
            gpu_mode: GpuMode::IntelOnly,
            commit_count: 0,
            config_hash: "abc123",
            wayland_symlink: Some(&wl_link),
            xauth_dir: &xauth_dir,
            desktop_dir: None,
            session: &sess,
            validated_folders: &[],
            extra_env: &[],
        };

        let args = build_run_args(&spec, "LEO").unwrap();
        let joined = args.join(" ");

        assert!(!args.contains(&"--privileged".to_string()));
        assert!(!joined.contains("--pid=host"));
        assert!(!joined.contains("docker.sock"));
        assert!(!joined.contains("prune"));
        assert!(!args.contains(&"--gpus".to_string()));
        assert!(!args.contains(&"--cpus".to_string()));
        assert!(joined.contains("--restart no"));
        assert!(args.contains(&"--init".to_string()));
        assert!(joined.contains("--memory 10g"));
        assert!(joined.contains("--shm-size 2g"));
        assert!(joined.contains("archboat-home:/home/dev"));
        assert!(!joined.contains("/tmp/.X11-unix:/tmp/.X11-unix"));
        assert!(joined.contains("--mount type=bind,src=/tmp/.X11-unix/X1,dst=/tmp/.X11-unix/X1,readonly"));
        let hash = |socket| compute_config_hash(&cfg, GpuMode::IntelOnly, &[], true, socket, true, &[]);
        assert_ne!(hash(sess.x11_mount()), hash(Some(Path::new("/tmp/.X11-unix/X2"))));
        let mut absent = sess.clone();
        absent.x11_socket_exists = false;
        let args = build_run_args(&RunSpec { session: &absent, ..spec }, "LEO").unwrap();
        assert!(!args.join(" ").contains("/tmp/.X11-unix"));
        assert!(joined.contains("/run/user/1000/pulse:/tmp/runtime/pulse-dir"));
        assert!(joined.contains("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native"));
        assert!(joined.contains(&format!("{}:/tmp/runtime/wayland-0", wl_link.display())));
        assert!(joined.contains("archboat.managed=true"));
        assert!(joined.contains("archboat.role=runtime"));
        assert!(joined.contains("archboat.instance=archboat"));
        assert!(joined.contains("archboat.commit_count=0"));
        assert!(joined.contains("--group-add 983"));
        assert!(joined.contains("--group-add 987"));
    }

    #[test]
    fn test_run_args_nvidia_mode_adds_gpus_all() {
        let mut cfg = Config::default();
        cfg.shared_folders.push(SharedFolder {
            host_path: PathBuf::from("/tmp/share"),
            container_path: PathBuf::from("/home/dev/share"),
            read_only: true,
        });
        let sess = sample_session();
        let xauth_dir = PathBuf::from("/home/akash/.local/share/archboat/x");
        let folder = ValidatedFolder {
            host_path: PathBuf::from("/tmp/share"),
            container_path: PathBuf::from("/home/dev/share"),
            read_only: true,
            sensitive_warning: None,
        };
        let spec = RunSpec {
            config: &cfg,
            image_ref: "archboat:latest",
            role: "runtime",
            instance: "archboat",
            gpu_mode: GpuMode::Nvidia,
            commit_count: 2,
            config_hash: "xyz",
            wayland_symlink: None,
            xauth_dir: &xauth_dir,
            desktop_dir: None,
            session: &sess,
            validated_folders: &[folder],
            extra_env: &[],
        };

        let args = build_run_args(&spec, "LEO").unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("--gpus all"));
        assert!(joined.contains("NVIDIA_DRIVER_CAPABILITIES=all"));
        assert!(joined.contains("archboat.gpu_mode=nvidia"));
        assert!(joined.contains("archboat.commit_count=2"));
        assert!(joined.contains("/tmp/share:/home/dev/share:ro"));
    }

    #[test]
    fn test_exec_args_omit_xauthority_when_unset_and_wrap_prime() {
        let sess = sample_session();
        let cmd = vec!["glxinfo".to_string(), "-B".to_string()];

        let no_xauth = build_exec_args(&ExecSpec {
            container_name: "archboat",
            interactive_tty: false,
            detached: false,
            prime: false,
            app_scale_percent: 100,
            session: &sess,
            has_xauth_file: false,
            exec_user: None,
            command: &cmd,
        })
        .unwrap();
        let joined_no = no_xauth.join(" ");
        assert!(!joined_no.contains("XAUTHORITY="));
        assert!(!joined_no.contains("QT_SCALE_FACTOR="));
        assert!(joined_no.contains("DISPLAY=:1"));
        assert!(joined_no.contains("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native"));
        assert!(!joined_no.contains("/usr/local/bin/prime"));
        assert_eq!(&no_xauth[no_xauth.len() - 2..], ["glxinfo", "-B"]);

        let with_prime = build_exec_args(&ExecSpec {
            container_name: "archboat",
            interactive_tty: false,
            detached: false,
            prime: true,
            app_scale_percent: 150,
            session: &sess,
            has_xauth_file: true,
            exec_user: Some((1000, 1000)),
            command: &cmd,
        })
        .unwrap();
        let joined_prime = with_prime.join(" ");
        assert!(joined_prime.contains("XAUTHORITY=/tmp/xauth/auth"));
        assert!(joined_prime.contains("QT_SCALE_FACTOR=1.5"));
        assert!(joined_prime.contains("GDK_DPI_SCALE=1.5"));
        assert!(joined_prime.contains("--user 1000:1000"));
        assert_eq!(
            &with_prime[with_prime.len() - 3..],
            ["/usr/local/bin/prime", "glxinfo", "-B"]
        );
    }

    #[test]
    fn test_assert_managed_labels_blocks_unlabeled_winboat_and_unlabeled_volume() {
        let winboat_labels = BTreeMap::new();
        assert!(assert_managed_labels(
            ResourceKind::Container,
            "WinBoat",
            &winboat_labels,
            None,
            false
        )
        .is_err());

        let unlabeled_vol = BTreeMap::new();
        assert!(assert_managed_labels(
            ResourceKind::Volume,
            "archboat-home",
            &unlabeled_vol,
            Some("archboat-home"),
            false
        )
        .is_err());

        let mut foreign_snap = BTreeMap::new();
        foreign_snap.insert(LABEL_MANAGED.to_string(), "true".to_string());
        foreign_snap.insert(LABEL_ROLE.to_string(), "snapshot".to_string());
        foreign_snap.insert(LABEL_INSTANCE.to_string(), "archboat".to_string());
        assert!(assert_managed_labels(
            ResourceKind::Image,
            "snap:1",
            &foreign_snap,
            Some("archboat-it-123"),
            true
        )
        .is_err());
    }

    #[test]
    fn test_disk_gate_rejects_under_10_gib() {
        let gib = 1024 * 1024 * 1024;
        assert!(evaluate_disk_gate(11 * gib, 2 * gib).is_err());
        assert!(evaluate_disk_gate(15 * gib, 2 * gib).is_ok());
    }

    #[test]
    fn test_dockerfile_contains_managed_labels_and_prime_script() {
        let df = render_dockerfile(1000, 1000, "base", "archboat", None);
        assert!(df.contains("FROM archlinux:latest"));
        assert!(df.contains("/usr/local/bin/prime"));
        assert!(df.contains("archboat.managed=\"true\""));
        assert!(df.contains("archboat-base-pkgs"));
        assert!(df.contains("https://mirrors.logal.dev/archlinux/"));
        assert!(!df.contains("--disable-download-timeout"));
        assert!(df.contains("[archboat]"));
    }

    #[test]
    fn test_exec_args_interactive_tty_sets_archboat_prompt_prefix() {
        let sess = sample_session();
        let cmd = vec!["bash".to_string(), "-l".to_string()];
        let args = build_exec_args(&ExecSpec {
            container_name: "archboat",
            interactive_tty: true,
            detached: false,
            prime: false,
            app_scale_percent: 100,
            session: &sess,
            has_xauth_file: false,
            exec_user: None,
            command: &cmd,
        })
        .unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("PROMPT_COMMAND="));
        assert!(joined.contains("[archboat]"));
    }

    #[test]
    fn test_run_args_hardened_mode_isolation_and_limits() {
        let cfg = Config {
            mode: OperatingMode::Hardened,
            ..Default::default()
        };
        let sess = sample_session();
        let folder = ValidatedFolder {
            host_path: PathBuf::from("/home/akash/Projects"),
            container_path: PathBuf::from("/home/dev/Projects"),
            read_only: false,
            sensitive_warning: None,
        };
        let hash = compute_config_hash(
            &cfg,
            GpuMode::Nvidia,
            &[983, 987],
            true,
            sess.x11_mount(),
            true,
            std::slice::from_ref(&folder),
        );
        let spec = RunSpec {
            config: &cfg,
            image_ref: "archboat:latest",
            role: "runtime",
            instance: "archboat",
            gpu_mode: GpuMode::Nvidia,
            commit_count: 0,
            config_hash: &hash,
            wayland_symlink: Some(Path::new("/home/akash/.local/share/archboat/wayland-sock")),
            xauth_dir: Path::new("/home/akash/.local/share/archboat/x"),
            desktop_dir: None,
            session: &sess,
            validated_folders: &[folder],
            extra_env: &[],
        };
        let support = HostSecuritySupport {
            seccomp_builtin: true,
            apparmor_available: true,
            storage_opt_supported: false,
        };
        let args = build_run_args_with_security(&spec, "LEO", support).unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("--cap-drop ALL"));
        assert!(joined.contains("--security-opt no-new-privileges:true"));
        assert!(joined.contains("--security-opt apparmor=docker-default"));
        assert!(joined.contains("--read-only"));
        assert!(joined.contains("/archboat/machine-id:/etc/machine-id:ro"));
        assert!(joined.contains("--pids-limit 256"));
        assert!(joined.contains("--memory 4g"));
        assert!(joined.contains("--cpus 2"));
        assert!(joined.contains("--network none"));
        assert!(joined.contains("--user "));
        assert!(!joined.contains("--privileged"));
        assert!(!joined.contains("/home/akash/Projects:/home/dev/Projects"));
        assert!(joined.contains("--gpus all"));
        assert!(joined.contains("WAYLAND_DISPLAY=wayland-0"));
        assert!(joined.contains("PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native"));
    }

    #[test]
    fn isolated_network_tiers_never_mount_host_session() {
        for network in [NetworkMode::Disabled,NetworkMode::ProxyOnly,NetworkMode::Bridge] {
        let cfg = Config {
            sandbox: crate::security::SandboxConfig {network,..crate::security::SandboxConfig::isolated_default()},
            mode: OperatingMode::Isolated,
            ..Default::default()
        };
        let sess = sample_session();
        let folder = ValidatedFolder {
            host_path: PathBuf::from("/home/akash/Projects"),
            container_path: PathBuf::from("/home/dev/Projects"),
            read_only: false,
            sensitive_warning: None,
        };
        let hash = compute_config_hash(
            &cfg,
            GpuMode::Nvidia,
            &[983, 987],
            true,
            sess.x11_mount(),
            true,
            std::slice::from_ref(&folder),
        );
        let spec = RunSpec {
            config: &cfg,
            image_ref: "archboat:latest",
            role: "runtime",
            instance: "archboat",
            gpu_mode: GpuMode::Nvidia,
            commit_count: 0,
            config_hash: &hash,
            wayland_symlink: Some(Path::new("/home/akash/.local/share/archboat/wayland-sock")),
            xauth_dir: Path::new("/home/akash/.local/share/archboat/x"),
            desktop_dir: None,
            session: &sess,
            validated_folders: &[folder],
            extra_env: &[],
        };
        let support = HostSecuritySupport {
            seccomp_builtin: true,
            apparmor_available: true,
            storage_opt_supported: false,
        };
        let joined = build_run_args_with_security(&spec, "LEO", support).unwrap().join(" ");
        for forbidden in ["--privileged","--read-only","--cap-add","--cap-drop","--gpus","--device","/home/akash/Projects","/tmp/.X11-unix","WAYLAND_DISPLAY=","PULSE_SERVER="] {
            assert!(!joined.contains(forbidden),"{forbidden}");
        }
        assert!(joined.contains("--pids-limit 512"));
        assert_eq!(joined.contains("--dns-option timeout:2 --dns-option attempts:5"), network == NetworkMode::Bridge);
        assert_eq!(joined.contains("--network none"), network != NetworkMode::Bridge);
        assert_eq!(joined.contains("--network archboat-sandbox"), network == NetworkMode::Bridge);
        assert_eq!(joined.contains(":/tmp/runtime/proxy:ro"), network == NetworkMode::ProxyOnly);
        }
    }

    #[test]
    fn render_node_grant_tracks_only_the_selected_isolated_hyprland_desktop() {
        let mut cfg = Config {
            mode: OperatingMode::Isolated,
            sandbox: crate::security::SandboxConfig::isolated_default(),
            ..Default::default()
        };
        let sess = sample_session();
        let mounts_gpu = |cfg: &Config| {
            let spec = RunSpec {
                config: cfg, image_ref: "archboat:latest", role: "test", instance: "archboat",
                gpu_mode: GpuMode::IntelOnly, commit_count: 0, config_hash: "test",
                wayland_symlink: None, xauth_dir: Path::new("/example/x"), desktop_dir: None,
                session: &sess, validated_folders: &[], extra_env: &[],
            };
            build_run_args(&spec, "guest").unwrap().join(" ").contains("renderD128")
        };
        cfg.desktop.render_node = true;
        cfg.desktop.enabled = true;
        assert!(!mounts_gpu(&cfg));
        cfg.desktop.wm = "hyprland".into();
        assert!(mounts_gpu(&cfg));
        cfg.desktop.enabled = false;
        assert!(!mounts_gpu(&cfg));
    }

    #[test]
    fn test_docker_cli_rejects_prune_commands() {
        let err = DockerCli::run_capture(&["system".to_string(), "prune".to_string(), "-f".to_string()]);
        assert!(err.is_err());
        let err2 = DockerCli::run_capture(&["image".to_string(), "prune".to_string()]);
        assert!(err2.is_err());
    }

    #[test]
    fn test_desktop_mount_and_config_hash_in_normal_and_hardened_modes() {
        let mut cfg = Config::default();
        let sess = sample_session();
        let desktop_dir = PathBuf::from("/home/akash/.local/share/archboat/desktop");
        let xauth_dir = PathBuf::from("/home/akash/.local/share/archboat/x");

        let hash_disabled =
            compute_config_hash(&cfg, GpuMode::IntelOnly, &[983], true, sess.x11_mount(), true, &[]);

        // Changing resolution/use_prime while disabled must not alter hash.
        cfg.desktop.resolution = "1920x1080".to_string();
        cfg.desktop.use_prime = true;
        let hash_disabled_2 =
            compute_config_hash(&cfg, GpuMode::IntelOnly, &[983], true, sess.x11_mount(), true, &[]);
        assert_eq!(hash_disabled, hash_disabled_2);

        // Disabled -> no desktop mount.
        let spec_disabled = RunSpec {
            config: &cfg,
            image_ref: "archboat:latest",
            role: "runtime",
            instance: "archboat",
            gpu_mode: GpuMode::IntelOnly,
            commit_count: 0,
            config_hash: &hash_disabled,
            wayland_symlink: None,
            xauth_dir: &xauth_dir,
            desktop_dir: Some(&desktop_dir),
            session: &sess,
            validated_folders: &[],
            extra_env: &[],
        };
        let args_disabled = build_run_args(&spec_disabled, "LEO").unwrap();
        assert!(!args_disabled.join(" ").contains("/tmp/runtime/desktop"));

        // Enabled -> hash changes, and mount is present in both Normal and Hardened modes.
        cfg.desktop.enabled = true;
        let hash_enabled =
            compute_config_hash(&cfg, GpuMode::IntelOnly, &[983], true, sess.x11_mount(), true, &[]);
        assert_ne!(hash_disabled, hash_enabled);

        let expected_mount = format!("{}:/tmp/runtime/desktop", desktop_dir.display());
        for mode in [OperatingMode::Normal, OperatingMode::Hardened] {
            cfg.mode = mode;
            let spec_enabled = RunSpec {
                config: &cfg,
                image_ref: "archboat:latest",
                role: "runtime",
                instance: "archboat",
                gpu_mode: GpuMode::IntelOnly,
                commit_count: 0,
                config_hash: &hash_enabled,
                wayland_symlink: None,
                xauth_dir: &xauth_dir,
                desktop_dir: Some(&desktop_dir),
                session: &sess,
                validated_folders: &[],
                extra_env: &[],
            };
            let args = build_run_args(&spec_enabled, "LEO").unwrap();
            assert!(
                args.contains(&expected_mount),
                "expected desktop mount in mode {mode:?}"
            );
        }
    }

    #[test]
    fn test_parse_batched_snapshot_images_json_extracts_sizes_and_labels() {
        let sample = r#"[
            {"Id":"sha256:aaa","RepoTags":["archboat-snapshot:1-1"],"Parent":"sha256:base","Size":123456,"Config":{"Labels":{"archboat.managed":"true","archboat.commit_count":"1","archboat.created_at":"1700000001"}}},
            {"Id":"sha256:bbb","RepoTags":[],"Parent":"sha256:aaa","Size":654321,"Config":{"Labels":{"archboat.managed":"true","archboat.commit_count":"2","archboat.created_at":"1700000002"}}}
        ]"#;
        let snaps = parse_snapshot_images_json(sample).unwrap();
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].size_bytes, 123456);
        assert_eq!(snaps[1].size_bytes, 654321);
        assert_eq!(snaps[1].commit_count, 2);
    }
}
