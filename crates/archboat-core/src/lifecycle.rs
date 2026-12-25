use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::autostart::{is_autostart_enabled, wait_for_session_sockets};
use crate::config::{validate_shared_folder, Config, Paths, ValidatedFolder};
use crate::docker::{
    assert_managed_labels, build_exec_args, build_run_args_with_security, check_free_disk_gate,
    compute_config_hash, current_uid_gid, detect_gpu_mode, docker_root_dir,
    ensure_no_unlabeled_collisions, host_uname_node, inspect_container, inspect_image,
    inspect_volume_labels, list_managed_snapshots, remove_managed_container, remove_managed_image,
    remove_managed_volume, render_dockerfile, render_minimal_test_dockerfile, sorted_dri_gids,
    ContainerInspectInfo, DockerCli, ExecSpec, GpuMode, ResourceKind, RunSpec, SnapshotImage,
    EST_COMMIT_BYTES, EST_IMAGE_BUILD_BYTES, LABEL_COMMIT_COUNT, LABEL_CONFIG_HASH,
    LABEL_CREATED_AT, LABEL_GPU_MODE, LABEL_INSTANCE, LABEL_MANAGED, LABEL_ROLE,
    LABEL_SNAPSHOT_NAME,
};
use crate::logs::{append_log, send_desktop_notification};
use crate::security::{probe_host_security_support, validate_snapshot_name};
use crate::session::{detect_host_session, is_live_unix_socket, HostSession};
use crate::{ArchBoatError, Result};

/// Recorded socket identity when a container started, used to detect stale live mounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeMountState {
    pub wayland_target: Option<PathBuf>,
    pub wayland_dev: Option<u64>,
    pub wayland_ino: Option<u64>,
    pub x11_target: Option<PathBuf>,
    pub x11_dev: Option<u64>,
    pub x11_ino: Option<u64>,
    pub pulse_dir: Option<PathBuf>,
    pub pulse_dir_dev: Option<u64>,
    pub pulse_dir_ino: Option<u64>,
}

/// Reason a running container's mounted socket went stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleMountReason {
    WaylandReplacedSamePath(PathBuf),
    WaylandSwitchedNewPath { old: PathBuf, new: PathBuf },
    WaylandSocketGone(PathBuf),
    X11SocketReplaced(PathBuf),
    PulseDirRecreated(PathBuf),
}

impl std::fmt::Display for StaleMountReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StaleMountReason::WaylandReplacedSamePath(p) => {
                write!(f, "Wayland socket '{}' was replaced while running", p.display())
            }
            StaleMountReason::WaylandSwitchedNewPath { old, new } => write!(
                f,
                "Wayland socket moved from '{}' to '{}' while running",
                old.display(),
                new.display()
            ),
            StaleMountReason::WaylandSocketGone(p) => {
                write!(f, "Wayland socket '{}' is no longer active", p.display())
            }
            StaleMountReason::X11SocketReplaced(p) => {
                write!(f, "X11 socket '{}' changed while running", p.display())
            }
            StaleMountReason::PulseDirRecreated(p) => write!(
                f,
                "PulseAudio directory '{}' was recreated while running",
                p.display()
            ),
        }
    }
}

/// Options controlling `create`.
#[derive(Debug, Clone, Default)]
pub struct CreateOptions {
    pub rebuild_image: bool,
    pub skip_package_restore: bool,
    pub is_test: bool,
    pub minimal_test_image: bool,
    pub session_override: Option<HostSession>,
    pub gpu_mode_override: Option<GpuMode>,
    pub extra_env: Vec<(String, String)>,
}

/// Options controlling `start` / `enter` / `exec`.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    pub wait_for_session: bool,
    pub restart_if_stale: bool,
    pub headless_menu: bool,
    pub is_test: bool,
    pub session_override: Option<HostSession>,
    pub gpu_mode_override: Option<GpuMode>,
    pub force_fail_recreate_for_test: bool,
}

/// Options controlling `update`.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub rebuild_image: bool,
    pub confirm_rebuild: bool,
    pub is_test: bool,
    pub minimal_test_image: bool,
    pub session_override: Option<HostSession>,
}

/// Lifecycle status summary returned by `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LifecycleStatus {
    pub container_exists: bool,
    pub container_running: bool,
    pub container_status: String,
    pub restart_policy: Option<String>,
    pub gpu_mode: Option<String>,
    pub commit_count: usize,
    pub snapshot_count: usize,
    pub home_volume_exists: bool,
    pub home_volume_managed: bool,
    pub needs_reconciliation: bool,
    pub stale_mount_reason: Option<String>,
    pub autostart_enabled: bool,
}

pub fn wayland_symlink_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join("wayland-sock")
}

fn runtime_state_path(paths: &Paths, instance: &str) -> PathBuf {
    paths.data_dir.join("state").join(format!("{instance}.json"))
}

fn save_runtime_mount_state(
    paths: &Paths,
    instance: &str,
    state: &RuntimeMountState,
) -> Result<()> {
    let path = runtime_state_path(paths, instance);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ArchBoatError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = serde_json::to_string_pretty(state)
        .map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    fs::write(&path, body).map_err(|source| ArchBoatError::Io { path, source })
}

fn load_runtime_mount_state(paths: &Paths, instance: &str) -> Option<RuntimeMountState> {
    let path = runtime_state_path(paths, instance);
    let body = fs::read_to_string(path).ok()?;
    serde_json::from_str(&body).ok()
}

fn remove_runtime_mount_state(paths: &Paths, instance: &str) {
    let _ = fs::remove_file(runtime_state_path(paths, instance));
}

/// Verify `socket_target` is a live Unix socket and atomically replace `link_path`.
pub fn atomic_update_wayland_symlink(socket_target: &Path, link_path: &Path) -> Result<()> {
    if !is_live_unix_socket(socket_target) {
        return Err(ArchBoatError::Environment(format!(
            "Wayland socket '{}' does not exist or is not listening; refusing to point symlink at it",
            socket_target.display()
        )));
    }
    let parent = link_path.parent().ok_or_else(|| {
        ArchBoatError::Environment(format!("Invalid symlink path '{}'", link_path.display()))
    })?;
    fs::create_dir_all(parent).map_err(|source| ArchBoatError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        link_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("wayland-sock"),
        std::process::id(),
        nonce
    );
    let tmp_link = parent.join(tmp_name);
    let _ = fs::remove_file(&tmp_link);

    std::os::unix::fs::symlink(socket_target, &tmp_link).map_err(|source| ArchBoatError::Io {
        path: tmp_link.clone(),
        source,
    })?;
    if let Err(source) = fs::rename(&tmp_link, link_path) {
        let _ = fs::remove_file(&tmp_link);
        return Err(ArchBoatError::Io {
            path: link_path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Copy `$XAUTHORITY` to `xauth_dir/auth` (`0600`) only when set and present.
pub fn refresh_xauth(session: &HostSession, xauth_dir: &Path) -> Result<bool> {
    fs::create_dir_all(xauth_dir).map_err(|source| ArchBoatError::Io {
        path: xauth_dir.to_path_buf(),
        source,
    })?;
    let dest = xauth_dir.join("auth");

    if let Some(src) = &session.xauthority {
        if src.is_file() {
            fs::copy(src, &dest).map_err(|source| ArchBoatError::Io {
                path: dest.clone(),
                source,
            })?;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o600)).map_err(|source| {
                ArchBoatError::Io {
                    path: dest.clone(),
                    source,
                }
            })?;
            return Ok(true);
        }
    }

    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    Ok(false)
}

fn stat_dev_ino(path: &Path) -> (Option<u64>, Option<u64>) {
    match fs::metadata(path) {
        Ok(m) => (Some(m.dev()), Some(m.ino())),
        Err(_) => (None, None),
    }
}

/// Capture current host socket inode metadata for stale-mount detection.
pub fn capture_runtime_mount_state(session: &HostSession) -> RuntimeMountState {
    let (wayland_target, wayland_dev, wayland_ino) = if session.wayland_socket_exists {
        if let Some(wl) = &session.wayland_socket {
            let (d, i) = stat_dev_ino(wl);
            (Some(wl.clone()), d, i)
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    let (pulse_dir, pulse_dir_dev, pulse_dir_ino) = if session.pulse_socket_exists {
        if let Some(pdir) = session.pulse_socket.as_ref().and_then(|p| p.parent()) {
            let (d, i) = stat_dev_ino(pdir);
            (Some(pdir.to_path_buf()), d, i)
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    let x11_target = session.x11_mount().map(Path::to_path_buf);
    let (x11_dev, x11_ino) = x11_target.as_deref().map(stat_dev_ino).unwrap_or_default();
    RuntimeMountState {
        x11_target,
        x11_dev,
        x11_ino,
        wayland_target,
        wayland_dev,
        wayland_ino,
        pulse_dir,
        pulse_dir_dev,
        pulse_dir_ino,
    }
}

/// Compare saved mount state at container start against current live host sockets.
pub fn detect_stale_mount(
    saved: &RuntimeMountState,
    live: &HostSession,
) -> Option<StaleMountReason> {
    if let Some(old_wl) = &saved.wayland_target {
        match &live.wayland_socket {
            Some(new_wl) if live.wayland_socket_exists => {
                if new_wl != old_wl {
                    return Some(StaleMountReason::WaylandSwitchedNewPath {
                        old: old_wl.clone(),
                        new: new_wl.clone(),
                    });
                }
                let (cur_dev, cur_ino) = stat_dev_ino(new_wl);
                if cur_dev != saved.wayland_dev || cur_ino != saved.wayland_ino {
                    return Some(StaleMountReason::WaylandReplacedSamePath(new_wl.clone()));
                }
            }
            _ => {
                return Some(StaleMountReason::WaylandSocketGone(old_wl.clone()));
            }
        }
    }

    if let Some(old_x11) = &saved.x11_target {
        if live.x11_mount() != Some(old_x11.as_path())
            || stat_dev_ino(old_x11) != (saved.x11_dev, saved.x11_ino)
        {
            return Some(StaleMountReason::X11SocketReplaced(old_x11.clone()));
        }
    }

    if let Some(old_pdir) = &saved.pulse_dir {
        let (cur_dev, cur_ino) = stat_dev_ino(old_pdir);
        if cur_dev.is_none() || cur_dev != saved.pulse_dir_dev || cur_ino != saved.pulse_dir_ino {
            return Some(StaleMountReason::PulseDirRecreated(old_pdir.clone()));
        }
    }

    None
}

/// Determine whether container creation-level config/DRI/GPU labels differ from desired config.
pub fn needs_reconciliation(info: &ContainerInspectInfo, desired_hash: &str) -> bool {
    info.labels
        .get(LABEL_CONFIG_HASH)
        .map(String::as_str)
        != Some(desired_hash)
}

/// Describe which creation-level properties changed so confirmation prompts explain why recreation is needed.
pub fn describe_reconciliation_diff(
    info: &ContainerInspectInfo,
    desired_gpu_mode: GpuMode,
    desired_dri_gids: &[u32],
) -> String {
    let mut diffs = Vec::new();
    let cur_gpu = info
        .labels
        .get(LABEL_GPU_MODE)
        .map(String::as_str)
        .unwrap_or("unknown");
    if cur_gpu != desired_gpu_mode.as_str() {
        diffs.push(format!("gpu_mode ({cur_gpu} -> {})", desired_gpu_mode.as_str()));
    }
    let desired_gids_csv: Vec<String> = desired_dri_gids.iter().map(u32::to_string).collect();
    let desired_gids = desired_gids_csv.join(",");
    let cur_gids = info
        .labels
        .get(crate::docker::LABEL_DRI_GIDS)
        .map(String::as_str)
        .unwrap_or("");
    if cur_gids != desired_gids {
        diffs.push(format!("/dev/dri gids ({cur_gids} -> {desired_gids})"));
    }
    if diffs.is_empty() {
        "configuration/mounts changed".to_string()
    } else {
        diffs.join(", ")
    }
}

/// Gate result before performing container recreation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileGate {
    Proceed,
    AskConfirmation(String),
    NotifyHeadlessOnly(String),
}

pub fn evaluate_reconcile_gate(
    container_name: &str,
    info: &ContainerInspectInfo,
    desired_gpu_mode: GpuMode,
    desired_dri_gids: &[u32],
    opts: &StartOptions,
) -> ReconcileGate {
    if opts.restart_if_stale {
        return ReconcileGate::Proceed;
    }
    let diff = describe_reconciliation_diff(info, desired_gpu_mode, desired_dri_gids);
    if opts.headless_menu {
        return ReconcileGate::NotifyHeadlessOnly(format!(
            "ArchBoat container '{container_name}' needs recreation ({diff}). Open ArchBoat to confirm."
        ));
    }
    let running_note = if info.running {
        " Running apps inside it will close."
    } else {
        ""
    };
    ReconcileGate::AskConfirmation(format!(
        "Container '{container_name}' needs recreation because {diff} (keeps archboat-home; creates a rollback snapshot).{running_note}"
    ))
}

/// Enforce commit count cap (`max_commit_layers`, default 8) without auto-flattening.
pub fn check_commit_cap(current_commits: usize, max_commit_layers: usize) -> Result<()> {
    if current_commits >= max_commit_layers {
        return Err(ArchBoatError::ConfirmationRequired(
            "archboat".to_string(),
            format!(
                "ArchBoat commit count ({current_commits}) reached cap ({max_commit_layers}). \
                 Auto-flattening is disabled because rebuilding from base image can discard edits in /etc and elsewhere outside /home/dev. \
                 Back up any system edits and run `archboat update --rebuild-image --yes-rebuild` after confirmation."
            ),
        ));
    }
    Ok(())
}

/// Select obsolete snapshot image IDs strictly filtered by managed+role+instance, ordered child-first.
pub fn select_snapshots_to_prune(
    snapshots: &[SnapshotImage],
    instance: &str,
    role: &str,
    max_snapshots: usize,
) -> Vec<String> {
    let mut matching: Vec<&SnapshotImage> = snapshots
        .iter()
        .filter(|s| {
            s.labels.get(LABEL_MANAGED).map(String::as_str) == Some("true")
                && s.labels.get(LABEL_ROLE).map(String::as_str) == Some(role)
                && s.labels.get(LABEL_INSTANCE).map(String::as_str) == Some(instance)
        })
        .collect();

    matching.sort_by(|a, b| {
        b.commit_count
            .cmp(&a.commit_count)
            .then_with(|| b.created_at_epoch.cmp(&a.created_at_epoch))
            .then_with(|| b.id.cmp(&a.id))
    });

    if matching.len() <= max_snapshots {
        return Vec::new();
    }

    let obsolete = &matching[max_snapshots..];
    let obsolete_ids: HashSet<&str> = obsolete.iter().map(|s| s.id.as_str()).collect();
    let mut remaining: Vec<&SnapshotImage> = obsolete.to_vec();
    let mut ordered = Vec::with_capacity(remaining.len());

    // Emit child images before their parent images so `docker rmi` deletes cleanly.
    while !remaining.is_empty() {
        let active_parents: HashSet<&str> =
            remaining.iter().map(|s| s.parent_id.as_str()).collect();
        let mut progress = false;
        let mut next_remaining = Vec::new();
        for item in remaining {
            if !active_parents.contains(item.id.as_str()) || !obsolete_ids.contains(item.id.as_str()) {
                ordered.push(item.id.clone());
                progress = true;
            } else {
                next_remaining.push(item);
            }
        }
        if !progress {
            for item in next_remaining {
                ordered.push(item.id.clone());
            }
            break;
        }
        remaining = next_remaining;
    }

    ordered
}

/// Abstract operations for testing zero-loss rename+rollback reconciliation deterministically.
pub trait ReconcileBackend {
    fn stop_container(&mut self, name: &str) -> Result<()>;
    fn start_container(&mut self, name: &str) -> Result<()>;
    fn commit_snapshot(
        &mut self,
        container: &str,
        snap_tag: &str,
        instance: &str,
        role: &str,
        commit_count: usize,
    ) -> Result<()>;
    fn rename_container(&mut self, old_name: &str, new_name: &str) -> Result<()>;
    fn create_and_start_from_snapshot(&mut self, snap_tag: &str, name: &str) -> Result<()>;
    fn remove_partial_container(&mut self, name: &str) -> Result<()>;
    fn remove_old_container(&mut self, prev_name: &str) -> Result<()>;
}

/// Execute zero-loss reconciliation, restoring old container name (and running state) & keeping
/// snapshot if new container creation fails.
pub fn reconcile_with_rollback<B: ReconcileBackend>(
    backend: &mut B,
    name: &str,
    prev_name: &str,
    snap_tag: &str,
    role: &str,
    next_commit_count: usize,
    was_running: bool,
) -> Result<()> {
    backend.stop_container(name)?;
    backend.commit_snapshot(name, snap_tag, name, role, next_commit_count)?;
    backend.rename_container(name, prev_name)?;

    if let Err(err) = backend.create_and_start_from_snapshot(snap_tag, name) {
        let mut rollback_errs = Vec::new();
        if let Err(e) = backend.remove_partial_container(name) {
            rollback_errs.push(format!("remove partial '{name}': {e}"));
        }
        if let Err(e) = backend.rename_container(prev_name, name) {
            rollback_errs.push(format!("restore '{prev_name}' -> '{name}': {e}"));
        } else if was_running {
            if let Err(e) = backend.start_container(name) {
                rollback_errs.push(format!("restart '{name}': {e}"));
            }
        }
        if !rollback_errs.is_empty() {
            return Err(ArchBoatError::Environment(format!(
                "{err} (WARNING: rollback incomplete: {})",
                rollback_errs.join("; ")
            )));
        }
        return Err(err);
    }

    backend.remove_old_container(prev_name)?;
    Ok(())
}

struct DockerReconcileBackend<'a> {
    cfg: &'a Config,
    runtime_role: &'a str,
    gpu_mode: GpuMode,
    config_hash: &'a str,
    wayland_symlink: Option<&'a Path>,
    xauth_dir: &'a Path,
    desktop_dir: Option<&'a Path>,
    session: &'a HostSession,
    validated_folders: &'a [ValidatedFolder],
    require_test_role: bool,
    force_fail_create: bool,
}

impl<'a> ReconcileBackend for DockerReconcileBackend<'a> {
    fn stop_container(&mut self, name: &str) -> Result<()> {
        if let Some(info) = inspect_container(name)? {
            assert_managed_labels(
                ResourceKind::Container,
                name,
                &info.labels,
                Some(&self.cfg.container_name),
                self.require_test_role,
            )?;
            if info.running {
                DockerCli::run_capture(&["stop".to_string(), name.to_string()])?;
            }
        }
        Ok(())
    }

    fn start_container(&mut self, name: &str) -> Result<()> {
        DockerCli::run_capture(&["start".to_string(), name.to_string()])?;
        Ok(())
    }

    fn commit_snapshot(
        &mut self,
        container: &str,
        snap_tag: &str,
        instance: &str,
        role: &str,
        commit_count: usize,
    ) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        DockerCli::run_capture(&[
            "commit".to_string(),
            "--change".to_string(),
            format!("LABEL {LABEL_MANAGED}=true"),
            "--change".to_string(),
            format!("LABEL {LABEL_ROLE}={role}"),
            "--change".to_string(),
            format!("LABEL {LABEL_INSTANCE}={instance}"),
            "--change".to_string(),
            format!("LABEL {LABEL_COMMIT_COUNT}={commit_count}"),
            "--change".to_string(),
            format!("LABEL {LABEL_CREATED_AT}={now}"),
            container.to_string(),
            snap_tag.to_string(),
        ])?;
        Ok(())
    }

    fn rename_container(&mut self, old_name: &str, new_name: &str) -> Result<()> {
        DockerCli::run_capture(&[
            "rename".to_string(),
            old_name.to_string(),
            new_name.to_string(),
        ])?;
        Ok(())
    }

    fn create_and_start_from_snapshot(&mut self, snap_tag: &str, _name: &str) -> Result<()> {
        if self.force_fail_create {
            // Deliberately create a container with an impossible command so partial cleanup + rollback is exercised live.
            let _ = DockerCli::run_capture(&[
                "run".to_string(),
                "-d".to_string(),
                "--name".to_string(),
                self.cfg.container_name.clone(),
                "--label".to_string(),
                format!("{LABEL_MANAGED}=true"),
                "--label".to_string(),
                format!("{LABEL_ROLE}={}", self.runtime_role),
                "--label".to_string(),
                format!("{LABEL_INSTANCE}={}", self.cfg.container_name),
                snap_tag.to_string(),
                "/nonexistent-archboat-rollback-test-binary".to_string(),
            ]);
            return Err(ArchBoatError::DockerCommand {
                command: "docker run (forced test failure)".to_string(),
                message: "simulated container recreation failure for rollback test".to_string(),
            });
        }

        let next_commits = self
            .commit_count_from_tag(snap_tag)
            .unwrap_or(1);
        let hostname = host_uname_node();
        let args = build_run_args_with_security(
            &RunSpec {
                config: self.cfg,
                image_ref: snap_tag,
                role: self.runtime_role,
                instance: &self.cfg.container_name,
                gpu_mode: self.gpu_mode,
                commit_count: next_commits,
                config_hash: self.config_hash,
                wayland_symlink: self.wayland_symlink,
                xauth_dir: self.xauth_dir,
                desktop_dir: self.desktop_dir,
                session: self.session,
                validated_folders: self.validated_folders,
                extra_env: &[],
            },
            &hostname,
            probe_host_security_support(),
        )?;
        DockerCli::run_capture(&args)?;

        initialize_runtime(self.cfg, self.require_test_role)?;
        let created = inspect_container(&self.cfg.container_name)?;
        if let Err(reason) = verify_recreated_container_health(created.as_ref(), self.cfg) {
            return Err(ArchBoatError::Environment(format!(
                "recreated container '{}' failed health check: {reason}",
                self.cfg.container_name
            )));
        }
        Ok(())
    }

    fn remove_partial_container(&mut self, name: &str) -> Result<()> {
        remove_managed_container(name, Some(&self.cfg.container_name), self.require_test_role)
    }

    fn remove_old_container(&mut self, prev_name: &str) -> Result<()> {
        remove_managed_container(
            prev_name,
            Some(&self.cfg.container_name),
            self.require_test_role,
        )
    }
}

impl<'a> DockerReconcileBackend<'a> {
    fn commit_count_from_tag(&self, snap_tag: &str) -> Option<usize> {
        let (_, labels, _) = inspect_image(snap_tag).ok()??;
        labels
            .get(LABEL_COMMIT_COUNT)
            .and_then(|s| s.parse::<usize>().ok())
    }
}

fn validate_all_shared_folders(cfg: &Config) -> Result<Vec<ValidatedFolder>> {
    if cfg.mode.is_sandbox() { return Ok(Vec::new()); }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/nonexistent-home"));
    let mut out = Vec::with_capacity(cfg.shared_folders.len());
    for folder in &cfg.shared_folders {
        let validated = validate_shared_folder(folder, &home, None)?;
        if let Some(warn) = &validated.sensitive_warning {
            eprintln!("{warn}");
        }
        out.push(validated);
    }
    Ok(out)
}

fn resolve_session(cfg: &Config, override_sess: Option<&HostSession>) -> HostSession {
    let mut session = override_sess.cloned().unwrap_or_else(detect_host_session);
    let isolated = cfg.mode == crate::security::OperatingMode::Isolated;
    let sandbox = cfg.mode.is_sandbox();
    if isolated || (sandbox && !cfg.sandbox.allow_wayland) {
        session.wayland_socket = None;
        session.wayland_socket_exists = false;
        session.wayland_display = None;
    }
    if isolated || (sandbox && !cfg.sandbox.allow_x11) {
        session.xauthority = None;
        session.display = None;
        session.x11_socket = None;
        session.x11_socket_exists = false;
    }
    if isolated || (sandbox && !cfg.sandbox.allow_audio) {
        session.pulse_socket = None;
        session.pulse_socket_exists = false;
    }
    if isolated || (sandbox && !cfg.sandbox.allow_gpu) {
        session.dri_devices.clear();
    }
    session
}

fn build_base_image(cfg: &Config, base_role: &str, minimal_test: bool, progress: Option<&(dyn Fn(String) + Sync)>) -> Result<()> {
    check_free_disk_gate(&docker_root_dir(), EST_IMAGE_BUILD_BYTES)?;
    let (uid, gid) = current_uid_gid();
    let dockerfile = if minimal_test {
        render_minimal_test_dockerfile(uid, gid, base_role, &cfg.container_name)
    } else {
        render_dockerfile(uid, gid, base_role, &cfg.container_name, None)
    };
    let args = vec![
        "build".to_string(),
        "-t".to_string(),
        cfg.image_name.clone(),
        "--build-arg".to_string(),
        format!("UID={uid}"),
        "--build-arg".to_string(),
        format!("GID={gid}"),
        "-".to_string(),
    ];
    DockerCli::run_streaming_build(&args, &dockerfile, progress)
}

fn ensure_managed_volume(cfg: &Config, vol_role: &str) -> Result<()> {
    if let Some(labels) = inspect_volume_labels(&cfg.home_volume)? {
        assert_managed_labels(
            ResourceKind::Volume,
            &cfg.home_volume,
            &labels,
            None,
            vol_role.starts_with("test"),
        )?;
        return Ok(());
    }

    DockerCli::run_capture(&[
        "volume".to_string(),
        "create".to_string(),
        "--label".to_string(),
        format!("{LABEL_MANAGED}=true"),
        "--label".to_string(),
        format!("{LABEL_ROLE}={vol_role}"),
        "--label".to_string(),
        format!("{LABEL_INSTANCE}={}", cfg.home_volume),
        cfg.home_volume.clone(),
    ])?;
    Ok(())
}

pub fn create(paths: &Paths, cfg: &Config, opts: &CreateOptions) -> Result<()> {
    create_with_progress(paths, cfg, opts, None)
}

pub fn create_with_progress(
    paths: &Paths,
    cfg: &Config,
    opts: &CreateOptions,
    progress: Option<&(dyn Fn(String) + Sync)>,
) -> Result<()> {
    ensure_no_unlabeled_collisions(cfg, true, true)?;
    if inspect_container(&cfg.container_name)?.is_some() {
        return Err(ArchBoatError::Environment(format!(
            "Container '{}' already exists. Use 'archboat start' or 'archboat destroy' first.",
            cfg.container_name
        )));
    }

    let base_role = if opts.is_test { "test-base" } else { "base" };
    let runtime_role = if opts.is_test { "test" } else { "runtime" };
    let vol_role = if opts.is_test { "test" } else { "home" };

    let report_phase = |percent: u8, phase: &str, msg: String| {
        if let Some(cb) = progress {
            cb(format!("__PHASE__|{percent}|{phase}|{msg}"));
        }
    };

    if opts.rebuild_image || inspect_image(&cfg.image_name)?.is_none() {
        report_phase(30, "build", format!("Building base image '{}'...", cfg.image_name));
        build_base_image(cfg, base_role, opts.is_test && opts.minimal_test_image, progress)?;
    } else {
        report_phase(45, "image", format!("Using cached base image '{}'...", cfg.image_name));
    }

    report_phase(55, "container", format!("Creating and starting container '{}'...", cfg.container_name));
    prepare_read_only_identity(paths, cfg)?;
    prepare_network(paths,cfg)?;
    ensure_managed_volume(cfg, vol_role)?;

    let session = resolve_session(cfg, opts.session_override.as_ref());
    let validated_folders = validate_all_shared_folders(cfg)?;
    let _ = refresh_xauth(&session, &paths.xauth_dir)?;

    let wl_link = wayland_symlink_path(paths);
    let wl_mount = if session.wayland_socket_exists {
        if let Some(wl_sock) = &session.wayland_socket {
            atomic_update_wayland_symlink(wl_sock, &wl_link)?;
            Some(wl_link.as_path())
        } else {
            None
        }
    } else {
        None
    };

    let gpu_mode = opts.gpu_mode_override.unwrap_or_else(detect_gpu_mode);
    let dri_gids = sorted_dri_gids(&session);
    let cfg_hash = compute_config_hash(
        cfg,
        gpu_mode,
        &dri_gids,
        wl_mount.is_some(),
        session.x11_mount(),
        session.pulse_socket_exists,
        &validated_folders,
    );
    let extra_refs: Vec<(&str, &str)> = opts
        .extra_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let hostname = host_uname_node();

    if cfg.desktop.enabled {
        crate::desktop_session::ensure_desktop_dir(&paths.desktop_dir)?;
    }

    let run_args = build_run_args_with_security(
        &RunSpec {
            config: cfg,
            image_ref: &cfg.image_name,
            role: runtime_role,
            instance: &cfg.container_name,
            gpu_mode,
            commit_count: 0,
            config_hash: &cfg_hash,
            wayland_symlink: wl_mount,
            xauth_dir: &paths.xauth_dir,
            desktop_dir: Some(&paths.desktop_dir),
            session: &session,
            validated_folders: &validated_folders,
            extra_env: &extra_refs,
        },
        &hostname,
        probe_host_security_support(),
    )?;
    DockerCli::run_capture(&run_args)?;
    report_phase(68, "runtime", "Initializing container runtime...".into());
    if let Err(err) = initialize_runtime(cfg, opts.minimal_test_image) {
        let _ = remove_managed_container(
            &cfg.container_name,
            Some(&cfg.container_name),
            opts.is_test,
        );
        return Err(err);
    }

    save_runtime_mount_state(paths, &cfg.container_name, &capture_runtime_mount_state(&session))?;
    if !opts.minimal_test_image && !opts.skip_package_restore {
        if cfg.mode == crate::security::OperatingMode::Hardened {
            let _ = append_log(
                &paths.logs_dir,
                "INFO",
                "Skipping package auto-restore in Hardened Mode",
            );
        } else {
            let manifest = crate::config::PackagesManifest::load_or_default(&paths.packages_file)?;
            if !manifest.pacman.is_empty() {
                report_phase(
                    75,
                    "packages",
                    format!(
                        "Restoring {} saved pacman package(s) (requires internet)...",
                        manifest.pacman.len()
                    ),
                );
                let report = crate::packages::restore_pacman(paths, cfg)?;
                if !report.pending_aur.is_empty() {
                    let _ = append_log(
                        &paths.logs_dir,
                        "INFO",
                        &format!(
                            "Pending AUR packages awaiting PKGBUILD review via 'archboat pkg restore': {}",
                            report.pending_aur.join(", ")
                        ),
                    );
                }
            }
            if cfg.desktop.enabled {
                report_phase(
                    85,
                    "desktop",
                    format!("Restoring {} desktop packages...", cfg.desktop.wm),
                );
                crate::desktop_session::restore_desktop_packages(paths, cfg)?;
            }
        }
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Created container '{}' (gpu_mode={})",
            cfg.container_name,
            gpu_mode.as_str()
        ),
    );
    Ok(())
}

pub fn start(paths: &Paths, cfg: &Config, opts: &StartOptions) -> Result<HostSession> {
    ensure_no_unlabeled_collisions(cfg, false, false)?;

    let mut session = resolve_session(cfg, opts.session_override.as_ref());
    if opts.wait_for_session && cfg.mode != crate::security::OperatingMode::Isolated && opts.session_override.is_none() {
        let rt = session.runtime_dir.clone().ok_or_else(|| {
            ArchBoatError::Environment("XDG_RUNTIME_DIR is not set".to_string())
        })?;
        let _ = wait_for_session_sockets(&rt, Duration::from_secs(30))?;
        session = resolve_session(cfg, None);
    }

    let info = inspect_container(&cfg.container_name)?.ok_or_else(|| {
        ArchBoatError::Environment(format!(
            "Container '{}' does not exist. Run 'archboat create' first.",
            cfg.container_name
        ))
    })?;
    assert_managed_labels(
        ResourceKind::Container,
        &cfg.container_name,
        &info.labels,
        Some(&cfg.container_name),
        opts.is_test,
    )?;

    let validated_folders = validate_all_shared_folders(cfg)?;
    let gpu_mode = opts.gpu_mode_override.unwrap_or_else(detect_gpu_mode);
    let dri_gids = sorted_dri_gids(&session);
    let wl_link = wayland_symlink_path(paths);
    let wl_mount = if session.wayland_socket_exists {
        Some(wl_link.as_path())
    } else {
        None
    };

    let desired_hash = compute_config_hash(
        cfg,
        gpu_mode,
        &dri_gids,
        wl_mount.is_some(),
        session.x11_mount(),
        session.pulse_socket_exists,
        &validated_folders,
    );
    prepare_read_only_identity(paths, cfg)?;
    prepare_network(paths,cfg)?;
    let drift = needs_reconciliation(&info, &desired_hash);

    if info.running && !drift {
        if let Some(saved) = load_runtime_mount_state(paths, &cfg.container_name) {
            if let Some(reason) = detect_stale_mount(&saved, &session) {
                if opts.headless_menu {
                    let msg = format!("{reason}. Restart ArchBoat when ready.");
                    let _ = append_log(&paths.logs_dir, "WARN", &msg);
                    send_desktop_notification("ArchBoat session socket stale", &msg, false);
                    return Err(ArchBoatError::Environment(msg));
                }
                if !opts.restart_if_stale {
                    return Err(ArchBoatError::ConfirmationRequired(
                        cfg.container_name.clone(),
                        format!(
                            "{reason}. Restarting '{}' will close any running apps inside it.",
                            cfg.container_name
                        ),
                    ));
                }
                if let Some(wl_sock) = &session.wayland_socket {
                    if session.wayland_socket_exists {
                        atomic_update_wayland_symlink(wl_sock, &wl_link)?;
                    }
                }
                let _ = refresh_xauth(&session, &paths.xauth_dir)?;
                DockerCli::run_capture(&["stop".to_string(), cfg.container_name.clone()])?;
                DockerCli::run_capture(&["start".to_string(), cfg.container_name.clone()])?;
                save_runtime_mount_state(
                    paths,
                    &cfg.container_name,
                    &capture_runtime_mount_state(&session),
                )?;
            }
        }
        if !opts.force_fail_recreate_for_test {
            initialize_runtime(cfg,opts.is_test)?;
            return Ok(session);
        }
    }

    if drift {
        match evaluate_reconcile_gate(&cfg.container_name, &info, gpu_mode, &dri_gids, opts) {
            ReconcileGate::Proceed => {}
            ReconcileGate::NotifyHeadlessOnly(msg) => {
                let _ = append_log(&paths.logs_dir, "WARN", &msg);
                send_desktop_notification("ArchBoat recreation required", &msg, false);
                return Err(ArchBoatError::Environment(msg));
            }
            ReconcileGate::AskConfirmation(msg) => {
                return Err(ArchBoatError::ConfirmationRequired(
                    cfg.container_name.clone(),
                    msg,
                ));
            }
        }
    }

    if let Some(wl_sock) = &session.wayland_socket {
        if session.wayland_socket_exists {
            atomic_update_wayland_symlink(wl_sock, &wl_link)?;
        }
    }
    let _ = refresh_xauth(&session, &paths.xauth_dir)?;

    if drift || opts.force_fail_recreate_for_test {
        let cur_commits = info
            .labels
            .get(LABEL_COMMIT_COUNT)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        check_commit_cap(cur_commits, cfg.max_commit_layers)?;
        check_free_disk_gate(&docker_root_dir(), EST_COMMIT_BYTES)?;

        let next_commits = cur_commits + 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let snap_role = if opts.is_test {
            "test-snapshot"
        } else {
            "snapshot"
        };
        let runtime_role = if opts.is_test { "test" } else { "runtime" };
        let snap_tag = format!("{}-snapshot:{}-{}", cfg.container_name, ts, next_commits);
        let prev_name = format!("{}-prev-{}", cfg.container_name, ts);

        if cfg.desktop.enabled {
            crate::desktop_session::ensure_desktop_dir(&paths.desktop_dir)?;
        }

        let mut backend = DockerReconcileBackend {
            cfg,
            runtime_role,
            gpu_mode,
            config_hash: &desired_hash,
            wayland_symlink: wl_mount,
            xauth_dir: &paths.xauth_dir,
            desktop_dir: Some(&paths.desktop_dir),
            session: &session,
            validated_folders: &validated_folders,
            require_test_role: opts.is_test,
            force_fail_create: opts.force_fail_recreate_for_test,
        };
        reconcile_with_rollback(
            &mut backend,
            &cfg.container_name,
            &prev_name,
            &snap_tag,
            snap_role,
            next_commits,
            info.running,
        )?;

        save_runtime_mount_state(
            paths,
            &cfg.container_name,
            &capture_runtime_mount_state(&session),
        )?;
        initialize_runtime(cfg, opts.is_test)?;

        if let Ok(snaps) = list_managed_snapshots(&cfg.container_name, snap_role) {
            for obsolete_id in select_snapshots_to_prune(
                &snaps,
                &cfg.container_name,
                snap_role,
                cfg.max_snapshots,
            ) {
                if let Err(err) =
                    remove_managed_image(&obsolete_id, Some(&cfg.container_name), opts.is_test)
                {
                    let _ = append_log(
                        &paths.logs_dir,
                        "WARN",
                        &format!("Failed to prune obsolete snapshot '{obsolete_id}': {err}"),
                    );
                }
            }
        }
        return Ok(session);
    } else if !info.running {
        DockerCli::run_capture(&["start".to_string(), cfg.container_name.clone()])?;
    }

    save_runtime_mount_state(paths, &cfg.container_name, &capture_runtime_mount_state(&session))?;
    initialize_runtime(cfg,opts.is_test)?;
    Ok(session)
}

pub fn stop(cfg: &Config, require_test_role: bool) -> Result<()> {
    let Some(info) = inspect_container(&cfg.container_name)? else {
        return Ok(());
    };
    assert_managed_labels(
        ResourceKind::Container,
        &cfg.container_name,
        &info.labels,
        Some(&cfg.container_name),
        require_test_role,
    )?;
    if info.running {
        DockerCli::run_capture(&["stop".to_string(), cfg.container_name.clone()])?;
    }
    Ok(())
}

pub fn enter(paths: &Paths, cfg: &Config, opts: &StartOptions) -> Result<i32> {
    let cmd = vec!["bash".to_string(), "-l".to_string()];
    exec_internal(paths, cfg, false, true, false, opts, &cmd)
}

pub fn exec_in_container(
    paths: &Paths,
    cfg: &Config,
    prime: bool,
    detached: bool,
    opts: &StartOptions,
    cmd: &[String],
) -> Result<i32> {
    exec_internal(paths, cfg, prime, false, detached, opts, cmd)
}

pub(crate) fn exec_in_started_container(
    paths: &Paths,
    cfg: &Config,
    session: HostSession,
    prime: bool,
    detached: bool,
    cmd: &[String],
) -> Result<i32> {
    exec_with_session(paths, cfg, session, prime, false, detached, cmd)
}

fn exec_internal(
    paths: &Paths,
    cfg: &Config,
    prime: bool,
    interactive_tty: bool,
    detached: bool,
    opts: &StartOptions,
    cmd: &[String],
) -> Result<i32> {
    let session = start(paths, cfg, opts)?;
    exec_with_session(paths, cfg, session, prime, interactive_tty, detached, cmd)
}

fn exec_with_session(
    paths: &Paths,
    cfg: &Config,
    mut session: HostSession,
    prime: bool,
    interactive_tty: bool,
    detached: bool,
    cmd: &[String],
) -> Result<i32> {
    let isolated = cfg.mode == crate::security::OperatingMode::Isolated;
    let has_xauth_file = !isolated && refresh_xauth(&session, &paths.xauth_dir)?;
    let mut private_cmd = Vec::new();
    if isolated && cfg.desktop.enabled {
        if matches!(cfg.desktop.wm.as_str(), "sway" | "hyprland") {
            private_cmd.extend(["sh".into(), "-c".into(), r#"for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
                if test -S "$sock"; then export WAYLAND_DISPLAY="${sock##*/}"; break; fi
            done
            exec "$@""#.into(), "archboat".into()]);
        } else {
            session.display = Some(crate::desktop_session::DESKTOP_DISPLAY.into());
        }
    }
    private_cmd.extend_from_slice(cmd);
    let exec_user = if cfg.mode == crate::security::OperatingMode::Hardened {
        Some(current_uid_gid())
    } else {
        None
    };
    let args = build_exec_args(&ExecSpec {
        container_name: &cfg.container_name,
        interactive_tty,
        detached,
        prime: prime && !isolated,
        app_scale_percent: cfg.app_scale_percent,
        session: &session,
        has_xauth_file,
        exec_user,
        command: &private_cmd,
    })?;
    DockerCli::run_inherit(&args)
}

pub fn status(paths: &Paths, cfg: &Config) -> Result<LifecycleStatus> {
    ensure_no_unlabeled_collisions(cfg, false, true)?;
    let info = inspect_container(&cfg.container_name)?;
    let vol_labels = inspect_volume_labels(&cfg.home_volume)?;
    let session = resolve_session(cfg, None);
    let validated = match validate_all_shared_folders(cfg) {
        Ok(v) => v,
        Err(err) => {
            let _ = append_log(
                &paths.logs_dir,
                "WARN",
                &format!("Shared folder validation failed during status check: {err}"),
            );
            Vec::new()
        }
    };
    let gpu_mode = detect_gpu_mode();
    let dri_gids = sorted_dri_gids(&session);
    let desired_hash = compute_config_hash(
        cfg,
        gpu_mode,
        &dri_gids,
        session.wayland_socket_exists,
        session.x11_mount(),
        session.pulse_socket_exists,
        &validated,
    );

    let systemd_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|c| c.join("systemd/user"))
        .unwrap_or_else(|| PathBuf::from("/nonexistent"));
    let autostart_enabled = is_autostart_enabled(&systemd_dir);

    let snap_role = "snapshot";
    let snapshot_count = list_managed_snapshots(&cfg.container_name, snap_role)
        .map(|s| s.len())
        .unwrap_or(0);

    let (
        container_exists,
        container_running,
        container_status,
        restart_policy,
        c_gpu_mode,
        commit_count,
        needs_rec,
        stale_reason,
    ) = match info {
        Some(c) => {
            let commits = c
                .labels
                .get(LABEL_COMMIT_COUNT)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let stale = if c.running {
                load_runtime_mount_state(paths, &cfg.container_name)
                    .and_then(|saved| detect_stale_mount(&saved, &session))
                    .map(|r| r.to_string())
            } else {
                None
            };
            (
                true,
                c.running,
                c.status.clone(),
                Some(c.restart_policy.clone()),
                c.labels.get(LABEL_GPU_MODE).cloned(),
                commits,
                needs_reconciliation(&c, &desired_hash),
                stale,
            )
        }
        None => (false, false, "not created".to_string(), None, None, 0, false, None),
    };

    Ok(LifecycleStatus {
        container_exists,
        container_running,
        container_status,
        restart_policy,
        gpu_mode: c_gpu_mode,
        commit_count,
        snapshot_count,
        home_volume_exists: vol_labels.is_some(),
        home_volume_managed: vol_labels
            .as_ref()
            .and_then(|l| l.get(LABEL_MANAGED))
            .map(String::as_str)
            == Some("true"),
        needs_reconciliation: needs_rec,
        stale_mount_reason: stale_reason,
        autostart_enabled,
    })
}

pub fn update(paths: &Paths, cfg: &Config, opts: &UpdateOptions) -> Result<()> {
    ensure_no_unlabeled_collisions(cfg, true, true)?;
    let start_opts = StartOptions {
        is_test: opts.is_test,
        session_override: opts.session_override.clone(),
        ..Default::default()
    };

    if opts.rebuild_image {
        if !opts.confirm_rebuild {
            return Err(ArchBoatError::ConfirmationRequired(
                cfg.container_name.clone(),
                "Rebuilding/flattening recreates the container from base image and WILL discard manual edits in /etc, /usr/local, and elsewhere outside /home/dev. Confirm with --yes-rebuild."
                    .to_string(),
            ));
        }
        check_free_disk_gate(&docker_root_dir(), EST_IMAGE_BUILD_BYTES)?;
        let base_role = if opts.is_test { "test-base" } else { "base" };
        let snap_role = if opts.is_test { "test-snapshot" } else { "snapshot" };
        build_base_image(cfg, base_role, opts.is_test && opts.minimal_test_image, None)?;

        if let Some(info) = inspect_container(&cfg.container_name)? {
            assert_managed_labels(
                ResourceKind::Container,
                &cfg.container_name,
                &info.labels,
                Some(&cfg.container_name),
                opts.is_test,
            )?;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let prev_name = format!("{}-prev-{}", cfg.container_name, ts);
            if info.running {
                if !(opts.is_test && opts.minimal_test_image) {
                    let _ = crate::packages::sync_manifest_from_container(paths, cfg);
                }
                DockerCli::run_capture(&["stop".to_string(), cfg.container_name.clone()])?;
            }
            DockerCli::run_capture(&[
                "rename".to_string(),
                cfg.container_name.clone(),
                prev_name.clone(),
            ])?;
            let create_res = create(
                paths,
                cfg,
                &CreateOptions {
                    rebuild_image: false,
                    is_test: opts.is_test,
                    minimal_test_image: opts.minimal_test_image,
                    session_override: opts.session_override.clone(),
                    ..Default::default()
                },
            );
            if let Err(err) = create_res {
                let rb_errs = rollback_after_failed_create(
                    &cfg.container_name,
                    &prev_name,
                    info.running,
                    opts.is_test,
                );
                if !rb_errs.is_empty() {
                    let msg = format!("{err} (WARNING: rollback incomplete: {})", rb_errs.join("; "));
                    let _ = append_log(&paths.logs_dir, "ERROR", &msg);
                    return Err(ArchBoatError::Environment(msg));
                }
                return Err(err);
            }
            let post_info = inspect_container(&cfg.container_name)?;
            if let Err(reason) = verify_recreated_container_health(post_info.as_ref(), cfg) {
                let rb_errs = rollback_after_failed_create(
                    &cfg.container_name,
                    &prev_name,
                    info.running,
                    opts.is_test,
                );
                let msg = if rb_errs.is_empty() {
                    format!("Post-rebuild health check failed ({reason}); rolled back to previous container")
                } else {
                    format!(
                        "Post-rebuild health check failed ({reason}); WARNING: rollback incomplete: {}",
                        rb_errs.join("; ")
                    )
                };
                let _ = append_log(&paths.logs_dir, "ERROR", &msg);
                return Err(ArchBoatError::Environment(msg));
            }
            remove_managed_container(&prev_name, Some(&cfg.container_name), opts.is_test)?;
        } else {
            create(
                paths,
                cfg,
                &CreateOptions {
                    rebuild_image: false,
                    is_test: opts.is_test,
                    minimal_test_image: opts.minimal_test_image,
                    session_override: opts.session_override.clone(),
                    ..Default::default()
                },
            )?;
        }

        let snaps = list_managed_snapshots(&cfg.container_name, snap_role)?;
        for obsolete_id in select_snapshots_to_prune(&snaps, &cfg.container_name, snap_role, 0) {
            remove_managed_image(&obsolete_id, Some(&cfg.container_name), opts.is_test)?;
        }
        return Ok(());
    }

    crate::packages::ensure_packages_mutable(cfg)?;
    let _ = start(paths, cfg, &start_opts)?;
    DockerCli::run_capture(&[
        "exec".to_string(),
        cfg.container_name.clone(),
        "sudo".to_string(),
        "pacman".to_string(),
        "-Syu".to_string(),
        "--noconfirm".to_string(),
    ])?;
    if let Err(err) = crate::packages::sync_manifest_from_container(paths, cfg) {
        let _ = append_log(
            &paths.logs_dir,
            "WARN",
            &format!("Packages updated, but failed to sync packages.toml: {err}"),
        );
        return Err(err);
    }
    Ok(())
}

pub fn destroy(
    paths: &Paths,
    cfg: &Config,
    purge_home: bool,
    confirmed_volume_name: Option<&str>,
    require_test_role: bool,
) -> Result<()> {
    if purge_home && confirmed_volume_name != Some(cfg.home_volume.as_str()) {
        return Err(ArchBoatError::ConfirmationRequired(
            cfg.home_volume.clone(),
            format!(
                "Deleting volume '{}' will permanently erase /home/dev. Confirm by passing volume name.",
                cfg.home_volume
            ),
        ));
    }

    remove_managed_container(
        &cfg.container_name,
        Some(&cfg.container_name),
        require_test_role,
    )?;
    remove_runtime_mount_state(paths, &cfg.container_name);

    if purge_home {
        // Strictly check archboat.managed=true label; NEVER delete an unlabeled volume even if name matches config.
        remove_managed_volume(&cfg.home_volume, Some(&cfg.home_volume), require_test_role)?;
        let wl = wayland_symlink_path(paths);
        if fs::symlink_metadata(&wl).is_ok() {
            let _ = fs::remove_file(wl);
        }
        let _ = crate::desktop::cleanup_all_managed_host_desktops(paths);
    }
    Ok(())
}

/// Named user snapshot for disposable environment recovery (`archboat sandbox snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSnapshotInfo {
    pub name: String,
    pub id: String,
    pub tag: String,
    pub created_at_epoch: i64,
}

fn sandbox_snapshot_role(is_test: bool) -> &'static str {
    if is_test {
        "test-sandbox-snapshot"
    } else {
        "sandbox-snapshot"
    }
}

fn sandbox_snapshot_tag(container_name: &str, snap_name: &str) -> String {
    if container_name == "archboat" {
        format!("archboat-sandbox:{snap_name}")
    } else {
        format!("archboat-sandbox-{container_name}:{snap_name}")
    }
}

/// Create a named snapshot of the current container rootfs (`archboat sandbox snapshot create <name>`).
pub fn sandbox_snapshot_create(
    paths: &Paths,
    cfg: &Config,
    name: &str,
    is_test: bool,
) -> Result<SandboxSnapshotInfo> {
    validate_snapshot_name(name)?;
    check_free_disk_gate(&docker_root_dir(), EST_COMMIT_BYTES)?;
    let info = inspect_container(&cfg.container_name)?.ok_or_else(|| {
        ArchBoatError::Environment(format!("Container '{}' does not exist", cfg.container_name))
    })?;
    assert_managed_labels(
        ResourceKind::Container,
        &cfg.container_name,
        &info.labels,
        Some(&cfg.container_name),
        is_test,
    )?;

    let role = sandbox_snapshot_role(is_test);
    let tag = sandbox_snapshot_tag(&cfg.container_name, name);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let commit_args = vec![
        "commit".to_string(),
        "--change".to_string(),
        format!("LABEL {LABEL_MANAGED}=true"),
        "--change".to_string(),
        format!("LABEL {LABEL_ROLE}={role}"),
        "--change".to_string(),
        format!("LABEL {LABEL_INSTANCE}={}", cfg.container_name),
        "--change".to_string(),
        format!("LABEL {LABEL_SNAPSHOT_NAME}={name}"),
        "--change".to_string(),
        format!("LABEL {LABEL_CREATED_AT}={ts}"),
        cfg.container_name.clone(),
        tag.clone(),
    ];
    let id = DockerCli::run_capture(&commit_args)?.trim().to_string();
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Created sandbox snapshot '{name}' ({tag})"),
    );
    Ok(SandboxSnapshotInfo {
        name: name.to_string(),
        id,
        tag,
        created_at_epoch: ts,
    })
}

/// List named sandbox snapshots for the configured container.
pub fn sandbox_snapshot_list(cfg: &Config, is_test: bool) -> Result<Vec<SandboxSnapshotInfo>> {
    let role = sandbox_snapshot_role(is_test);
    let snaps = list_managed_snapshots(&cfg.container_name, role)?;
    let mut out: Vec<SandboxSnapshotInfo> = snaps
        .into_iter()
        .map(|s| {
            let name = s
                .labels
                .get(LABEL_SNAPSHOT_NAME)
                .cloned()
                .unwrap_or_else(|| s.id.clone());
            let tag = s
                .repo_tags
                .first()
                .cloned()
                .unwrap_or_else(|| s.id.clone());
            SandboxSnapshotInfo {
                name,
                id: s.id,
                tag,
                created_at_epoch: s.created_at_epoch,
            }
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at_epoch));
    Ok(out)
}

fn build_snapshot_restore_options(opts: &CreateOptions) -> CreateOptions {
    let mut restore_opts = opts.clone();
    restore_opts.rebuild_image = false;
    restore_opts.skip_package_restore = true;
    restore_opts
}

/// Restore the container from a named sandbox snapshot while preserving `/home/dev` and rolling
/// back safely if recreation fails.
pub fn sandbox_snapshot_restore(
    paths: &Paths,
    cfg: &Config,
    name: &str,
    opts: &CreateOptions,
) -> Result<()> {
    validate_snapshot_name(name)?;
    let snaps = sandbox_snapshot_list(cfg, opts.is_test)?;
    let snap = snaps
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| ArchBoatError::Environment(format!("Sandbox snapshot '{name}' not found")))?;

    let mut restore_cfg = cfg.clone();
    restore_cfg.image_name = snap.tag.clone();
    let restore_opts = build_snapshot_restore_options(opts);

    recreate_with_rollback(paths, &restore_cfg, &restore_opts)?;
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Restored sandbox snapshot '{name}' (preserved /home/dev)"),
    );
    Ok(())
}

pub(crate) fn verify_recreated_container_health(
    info: Option<&ContainerInspectInfo>,
    cfg: &Config,
) -> std::result::Result<(), String> {
    let Some(c) = info else {
        return Err("recreated container missing after create".to_string());
    };
    if !c.running {
        return Err(format!("recreated container is not running (status: {})", c.status));
    }
    if cfg.desktop.enabled {
        let has_desktop_mount = c
            .security
            .mounts
            .iter()
            .any(|m| m.destination == "/tmp/runtime/desktop");
        if !has_desktop_mount {
            return Err("recreated container is missing /tmp/runtime/desktop mount".to_string());
        }
    }
    Ok(())
}

fn rollback_after_failed_create(
    container_name: &str,
    prev_name: &str,
    was_running: bool,
    is_test: bool,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(err) = remove_managed_container(container_name, Some(container_name), is_test) {
        errors.push(format!("remove partial '{container_name}': {err}"));
    }
    if let Err(err) = DockerCli::run_capture(&[
        "rename".to_string(),
        prev_name.to_string(),
        container_name.to_string(),
    ]) {
        errors.push(format!("restore '{prev_name}' -> '{container_name}': {err}"));
    } else if was_running {
        if let Err(err) =
            DockerCli::run_capture(&["start".to_string(), container_name.to_string()])
        {
            errors.push(format!("restart '{container_name}': {err}"));
        }
    }
    errors
}

fn recreate_with_rollback(paths: &Paths, cfg: &Config, opts: &CreateOptions) -> Result<()> {
    if let Some(info) = inspect_container(&cfg.container_name)? {
        assert_managed_labels(
            ResourceKind::Container,
            &cfg.container_name,
            &info.labels,
            Some(&cfg.container_name),
            opts.is_test,
        )?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let prev_name = format!("{}-prev-{}", cfg.container_name, ts);
        if info.running {
            DockerCli::run_capture(&["stop".to_string(), cfg.container_name.clone()])?;
        }
        DockerCli::run_capture(&[
            "rename".to_string(),
            cfg.container_name.clone(),
            prev_name.clone(),
        ])?;
        if let Err(err) = create(paths, cfg, opts) {
            let rb_errs = rollback_after_failed_create(
                &cfg.container_name,
                &prev_name,
                info.running,
                opts.is_test,
            );
            if !rb_errs.is_empty() {
                let msg = format!("{err} (WARNING: rollback incomplete: {})", rb_errs.join("; "));
                let _ = append_log(&paths.logs_dir, "ERROR", &msg);
                return Err(ArchBoatError::Environment(msg));
            }
            return Err(err);
        }
        let post_info = inspect_container(&cfg.container_name)?;
        if let Err(reason) = verify_recreated_container_health(post_info.as_ref(), cfg) {
            let rb_errs = rollback_after_failed_create(
                &cfg.container_name,
                &prev_name,
                info.running,
                opts.is_test,
            );
            let msg = if rb_errs.is_empty() {
                format!("Post-recreate health check failed ({reason}); rolled back to previous container")
            } else {
                format!(
                    "Post-recreate health check failed ({reason}); WARNING: rollback incomplete: {}",
                    rb_errs.join("; ")
                )
            };
            let _ = append_log(&paths.logs_dir, "ERROR", &msg);
            return Err(ArchBoatError::Environment(msg));
        }
        remove_managed_container(&prev_name, Some(&cfg.container_name), opts.is_test)?;
    } else {
        create(paths, cfg, opts)?;
    }
    Ok(())
}

/// Reset the disposable container rootfs back to the clean base image, preserving `/home/dev`
/// unless `purge_home` is explicitly requested and confirmed by exact volume name.
pub fn sandbox_reset(
    paths: &Paths,
    cfg: &Config,
    purge_home: bool,
    confirmed_volume_name: Option<&str>,
    opts: &CreateOptions,
) -> Result<()> {
    if purge_home {
        if confirmed_volume_name != Some(cfg.home_volume.as_str()) {
            return Err(ArchBoatError::ConfirmationRequired(
                cfg.home_volume.clone(),
                format!(
                    "Resetting with --purge-home will erase '{}'. Confirm by passing exact volume name.",
                    cfg.home_volume
                ),
            ));
        }
        if inspect_container(&cfg.container_name)?.is_some() {
            destroy(paths, cfg, true, confirmed_volume_name, opts.is_test)?;
        } else {
            remove_managed_volume(&cfg.home_volume, Some(&cfg.home_volume), opts.is_test)?;
        }
        create(paths, cfg, opts)?;
    } else {
        recreate_with_rollback(paths, cfg, opts)?;
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!(
            "Reset container '{}' from '{}' (purge_home={})",
            cfg.container_name, cfg.image_name, purge_home
        ),
    );
    Ok(())
}

/// Remove a specific snapshot image (strictly label-checked) — exported for integration tests & cleanup.
pub fn delete_managed_snapshot(
    image_id: &str,
    instance: &str,
    require_test_role: bool,
) -> Result<()> {
    remove_managed_image(image_id, Some(instance), require_test_role)
}

fn prepare_network(paths: &Paths, cfg: &Config) -> Result<()> {
    use crate::security::NetworkMode;
    if !cfg.mode.is_sandbox() {
        crate::sandbox_proxy::stop_if_running();
        return Ok(());
    }
    match cfg.sandbox.network {
        NetworkMode::Disabled => {
            crate::sandbox_proxy::stop_if_running();
            Ok(())
        }
        NetworkMode::Bridge => {
            crate::sandbox_proxy::stop_if_running();
            let name = "archboat-sandbox";
            let inspect = || DockerCli::run_capture(&["network".into(),"inspect".into(),name.into()]);
            if inspect().is_err() {
                DockerCli::run_capture(&["network".into(),"create".into(),"--driver".into(),"bridge".into(),"--label".into(),format!("{LABEL_MANAGED}=true"),"--opt".into(),"com.docker.network.bridge.enable_icc=false".into(),name.into()])?;
            }
            let networks: serde_json::Value = serde_json::from_str(&inspect()?).map_err(|e| ArchBoatError::Environment(e.to_string()))?;
            let net = &networks[0];
            if net["Driver"] != "bridge" || net["Labels"][LABEL_MANAGED] != "true" || net["Options"]["com.docker.network.bridge.enable_icc"] != "false" {
                return Err(ArchBoatError::Environment("archboat-sandbox exists with incompatible settings or ownership".into()));
            }
            Ok(())
        }
        NetworkMode::ProxyOnly => crate::sandbox_proxy::ensure_running(&paths.data_dir.join("proxy")),
    }
}

/// A read-only root cannot generate a D-Bus identity in place. Give the guest
/// a stable, random ID independent of the host and the base image.
fn prepare_read_only_identity(paths: &Paths, cfg: &Config) -> Result<()> {
    if cfg.mode != crate::security::OperatingMode::Hardened || !cfg.sandbox.read_only_rootfs {
        return Ok(());
    }
    let path = paths.data_dir.join("machine-id");
    let prepare = || -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        fs::create_dir_all(&paths.data_dir)?;
        if !path.try_exists()? {
            let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?.replace('-', "");
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o444).open(&path)?;
            file.write_all(uuid.as_bytes())?;
        }
        if !path.symlink_metadata()?.file_type().is_file() {
            return Err(std::io::Error::other("expected a regular machine-id file"));
        }
        let id = fs::read_to_string(&path)?;
        let id = id.trim_end();
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || id.bytes().all(|b| b == b'0')
        {
            return Err(std::io::Error::other("invalid guest machine-id"));
        }
        Ok(())
    };
    prepare().map_err(|source| ArchBoatError::Io { path, source })
}

fn initialize_runtime(cfg: &Config, minimal: bool) -> Result<()> {
    if minimal {return Ok(());}
    DockerCli::run_capture(&[
        "exec".into(), "-u".into(), "0".into(), cfg.container_name.clone(),
        "sh".into(), "-ec".into(), include_str!("init-runtime.sh").into(),
    ])?;
    if cfg.mode.is_sandbox() && cfg.sandbox.network == crate::security::NetworkMode::ProxyOnly {
        DockerCli::run_capture(&["exec".into(),cfg.container_name.clone(),"sh".into(),"-ec".into(),
            "command -v socat >/dev/null || command -v python3 >/dev/null || { echo 'Proxy requires socat. Install socat using Bridge or rebuild the base image.' >&2; exit 1; }".into()])?;
        if cfg.mode == crate::security::OperatingMode::Isolated {
            DockerCli::run_capture(&["exec".into(),"-u".into(),"0".into(),cfg.container_name.clone(),"sh".into(),"-ec".into(),
                r#"printf '%s\n' 'Defaults env_keep += "http_proxy https_proxy HTTP_PROXY HTTPS_PROXY no_proxy NO_PROXY"' > /etc/sudoers.d/archboat-proxy && chmod 0440 /etc/sudoers.d/archboat-proxy"#.into()])?;
        }
        let ready = || DockerCli::run_capture(&[
            "exec".into(), cfg.container_name.clone(), "grep".into(), "-E".into(),
            "0100007F:1FB6 +00000000:0000 +0A".into(), "/proc/net/tcp".into(),
        ]).is_ok();
        if ready() { return Ok(()); }
        let mut args = vec!["exec".into(),"-d".into(),cfg.container_name.clone()];
        args.extend(crate::sandbox_proxy::build_container_proxy_forwarder_cmd());
        DockerCli::run_capture(&args)?;
        for _ in 0..20 {
            if ready() { return Ok(()); }
            std::thread::sleep(Duration::from_millis(75));
        }
        return Err(ArchBoatError::Environment("Proxy forwarder did not listen on 127.0.0.1:8118".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use crate::session::SessionType;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    fn make_snap(
        id: &str,
        parent: &str,
        inst: &str,
        role: &str,
        ts: i64,
        commits: usize,
    ) -> SnapshotImage {
        let mut labels = BTreeMap::new();
        labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
        labels.insert(LABEL_INSTANCE.to_string(), inst.to_string());
        labels.insert(LABEL_ROLE.to_string(), role.to_string());
        labels.insert(LABEL_COMMIT_COUNT.to_string(), commits.to_string());
        SnapshotImage {
            id: id.to_string(),
            repo_tags: vec![],
            parent_id: parent.to_string(),
            created_at_epoch: ts,
            commit_count: commits,
            size_bytes: 0,
            labels,
        }
    }

    #[test]
    fn test_atomic_wayland_symlink_requires_live_socket_and_replaces_atomically() {
        let tmp = tempdir().unwrap();
        let sock_a = tmp.path().join("sock-a");
        let sock_b = tmp.path().join("sock-b");
        let dead_sock = tmp.path().join("dead-sock");
        let link = tmp.path().join("wayland-sock");

        std::fs::write(&dead_sock, b"not a socket").unwrap();
        assert!(atomic_update_wayland_symlink(&dead_sock, &link).is_err());
        assert!(!link.exists());

        let unbound_path = tmp.path().join("unbound-sock");
        {
            use std::os::unix::io::AsRawFd;
            let l = UnixListener::bind(&unbound_path).unwrap();
            // Shut down listener explicitly so parallel test Command::new fork() windows cannot hold the listen state alive.
            unsafe {
                libc::shutdown(l.as_raw_fd(), libc::SHUT_RDWR);
            }
        }
        assert!(atomic_update_wayland_symlink(&unbound_path, &link).is_err());

        let _la = UnixListener::bind(&sock_a).unwrap();
        let _lb = UnixListener::bind(&sock_b).unwrap();
        atomic_update_wayland_symlink(&sock_a, &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), sock_a);

        atomic_update_wayland_symlink(&sock_b, &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), sock_b);
    }

    #[test]
    fn read_only_dbus_identity_is_private_stable_and_never_follows_symlinks() {
        let dir = tempdir().unwrap();
        let paths = Paths::from_roots(dir.path(), dir.path());
        let file = paths.data_dir.join("machine-id");
        let mut cfg = Config::default();
        prepare_read_only_identity(&paths, &cfg).unwrap();
        assert!(!file.exists());
        cfg.mode = crate::security::OperatingMode::Hardened;
        prepare_read_only_identity(&paths, &cfg).unwrap();
        let id = fs::read_to_string(&file).unwrap();
        assert_eq!(id.trim().len(), 32);
        prepare_read_only_identity(&paths, &cfg).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), id);
        let other = dir.path().join("other");
        fs::rename(&file, &other).unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        assert!(prepare_read_only_identity(&paths, &cfg).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), id);
    }

    #[test]
    fn test_stale_mount_detection_handles_wayland_same_new_and_pulse_dir() {
        let tmp = tempdir().unwrap();
        let rt = tmp.path().join("rt");
        let pulse_dir = rt.join("pulse");
        std::fs::create_dir_all(&pulse_dir).unwrap();
        let wl1 = rt.join("wayland-1");
        let ps = pulse_dir.join("native");
        let l_wl1 = UnixListener::bind(&wl1).unwrap();
        let l_ps1 = UnixListener::bind(&ps).unwrap();

        let make_sess = |wl_path: PathBuf| HostSession {
            session_type: SessionType::Wayland,
            desktop: Some("Hyprland".to_string()),
            runtime_dir: Some(rt.clone()),
            wayland_display: wl_path.file_name().map(|n| n.to_string_lossy().to_string()),
            wayland_socket: Some(wl_path.clone()),
            wayland_socket_exists: wl_path.exists(),
            display: Some(":1".to_string()),
            x11_socket: None,
            x11_socket_exists: false,
            xauthority: None,
            pulse_socket: Some(ps.clone()),
            pulse_socket_exists: ps.exists(),
            graphical_session_active: Some(true),
            dri_devices: vec![],
        };

        let sess1 = make_sess(wl1.clone());
        let saved = capture_runtime_mount_state(&sess1);
        assert_eq!(detect_stale_mount(&saved, &sess1), None);

        let mut x11 = sess1.clone();
        let x = rt.join("X1");
        let _old = UnixListener::bind(&x).unwrap();
        x11.x11_socket = Some(x.clone());
        x11.x11_socket_exists = true;
        let x11_saved = capture_runtime_mount_state(&x11);
        assert_eq!(detect_stale_mount(&x11_saved, &x11), None);
        std::fs::remove_file(&x).unwrap();
        let _new = UnixListener::bind(&x).unwrap();
        assert!(detect_stale_mount(&x11_saved, &x11).is_some());

        drop(l_ps1);
        std::fs::remove_file(&ps).unwrap();
        let _l_ps2 = UnixListener::bind(&ps).unwrap();
        assert_eq!(detect_stale_mount(&saved, &make_sess(wl1.clone())), None);

        drop(l_wl1);
        std::fs::remove_file(&wl1).unwrap();
        let _l_wl1_new = UnixListener::bind(&wl1).unwrap();
        assert!(matches!(
            detect_stale_mount(&saved, &make_sess(wl1.clone())),
            Some(StaleMountReason::WaylandReplacedSamePath(_))
        ));

        let wl0 = rt.join("wayland-0");
        let _l_wl0 = UnixListener::bind(&wl0).unwrap();
        assert!(matches!(
            detect_stale_mount(&saved, &make_sess(wl0)),
            Some(StaleMountReason::WaylandSwitchedNewPath { .. })
        ));

        let saved2 = capture_runtime_mount_state(&make_sess(wl1.clone()));
        let pulse_moved = rt.join("pulse-old");
        std::fs::rename(&pulse_dir, &pulse_moved).unwrap();
        std::fs::create_dir_all(&pulse_dir).unwrap();
        let _l_ps3 = UnixListener::bind(&ps).unwrap();
        assert!(matches!(
            detect_stale_mount(&saved2, &make_sess(wl1)),
            Some(StaleMountReason::PulseDirRecreated(_))
        ));
    }

    #[test]
    fn test_snapshot_pruning_filters_by_instance_and_role_and_orders_child_first() {
        let snaps = vec![
            make_snap("id1", "base", "archboat", "snapshot", 100, 1),
            make_snap("id2", "id1", "archboat", "snapshot", 200, 2),
            make_snap("id3", "id2", "archboat", "snapshot", 300, 3),
            make_snap("other-inst", "base", "archboat-it-99", "snapshot", 50, 1),
            make_snap("test-snap", "base", "archboat", "test-snapshot", 50, 1),
        ];

        let to_prune = select_snapshots_to_prune(&snaps, "archboat", "snapshot", 1);
        assert_eq!(to_prune, vec!["id2".to_string(), "id1".to_string()]);
    }

    #[test]
    fn test_commit_cap_of_8_never_auto_flattens() {
        assert!(check_commit_cap(7, 8).is_ok());
        let err = check_commit_cap(8, 8).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("/etc") || msg.contains("rebuild") || msg.contains("confirmation"));
    }

    #[test]
    fn test_needs_reconciliation_only_on_config_hash_change() {
        let mut labels = BTreeMap::new();
        labels.insert(LABEL_CONFIG_HASH.to_string(), "hash_a".to_string());
        labels.insert(LABEL_GPU_MODE.to_string(), "intel-only".to_string());
        let info = ContainerInspectInfo {
            id: "123".to_string(),
            name: "archboat".to_string(),
            running: false,
            status: "exited".to_string(),
            image_id: "img".to_string(),
            restart_policy: "no".to_string(),
            labels,
            security: Default::default(),
        };
        assert!(!needs_reconciliation(&info, "hash_a"));
        assert!(needs_reconciliation(&info, "hash_b"));

        // Stopped container with drift MUST ask confirmation and explain what changed (never reconcile silently).
        let gate_interactive = evaluate_reconcile_gate(
            "archboat",
            &info,
            GpuMode::Nvidia,
            &[983, 987],
            &StartOptions::default(),
        );
        match gate_interactive {
            ReconcileGate::AskConfirmation(msg) => {
                assert!(msg.contains("gpu_mode (intel-only -> nvidia)"));
                assert!(msg.contains("archboat-home"));
            }
            other => panic!("expected AskConfirmation, got {other:?}"),
        }

        // Menu launch MUST notify and never recreate automatically.
        let gate_menu = evaluate_reconcile_gate(
            "archboat",
            &info,
            GpuMode::Nvidia,
            &[983, 987],
            &StartOptions {
                headless_menu: true,
                ..Default::default()
            },
        );
        assert!(matches!(gate_menu, ReconcileGate::NotifyHeadlessOnly(_)));
    }

    struct MockBackend {
        fail_create: bool,
        events: Vec<String>,
        current_container: Option<String>,
        snapshots: Vec<String>,
    }

    impl ReconcileBackend for MockBackend {
        fn stop_container(&mut self, name: &str) -> Result<()> {
            self.events.push(format!("stop:{name}"));
            Ok(())
        }
        fn start_container(&mut self, name: &str) -> Result<()> {
            self.events.push(format!("start:{name}"));
            Ok(())
        }
        fn commit_snapshot(
            &mut self,
            c: &str,
            snap: &str,
            _i: &str,
            _r: &str,
            _n: usize,
        ) -> Result<()> {
            self.events.push(format!("commit:{c}->{snap}"));
            self.snapshots.push(snap.to_string());
            Ok(())
        }
        fn rename_container(&mut self, old: &str, new: &str) -> Result<()> {
            self.events.push(format!("rename:{old}->{new}"));
            if self.current_container.as_deref() == Some(old) {
                self.current_container = Some(new.to_string());
            }
            Ok(())
        }
        fn create_and_start_from_snapshot(&mut self, snap: &str, name: &str) -> Result<()> {
            self.events.push(format!("create:{snap}->{name}"));
            if self.fail_create {
                return Err(crate::ArchBoatError::DockerCommand {
                    command: "run".to_string(),
                    message: "simulated failure".to_string(),
                });
            }
            self.current_container = Some(name.to_string());
            Ok(())
        }
        fn remove_partial_container(&mut self, name: &str) -> Result<()> {
            self.events.push(format!("rm_partial:{name}"));
            Ok(())
        }
        fn remove_old_container(&mut self, prev: &str) -> Result<()> {
            self.events.push(format!("rm_old:{prev}"));
            Ok(())
        }
    }

    #[test]
    fn test_reconcile_rollback_restores_old_name_and_keeps_snapshot() {
        let mut backend = MockBackend {
            fail_create: true,
            events: vec![],
            current_container: Some("archboat-it".to_string()),
            snapshots: vec![],
        };
        let res = reconcile_with_rollback(
            &mut backend,
            "archboat-it",
            "archboat-it-prev-1",
            "archboat-it-snap:1",
            "test-snapshot",
            1,
            true,
        );
        assert!(res.is_err());
        assert_eq!(backend.current_container.as_deref(), Some("archboat-it"));
        assert_eq!(backend.snapshots, vec!["archboat-it-snap:1".to_string()]);
        assert!(!backend.events.iter().any(|e| e.starts_with("rm_old:")));
        assert!(
            backend.events.contains(&"start:archboat-it".to_string()),
            "rollback must restart previously running container"
        );
    }

    #[test]
    fn test_snapshot_restore_options_preserve_runtime_initialization() {
        let base = CreateOptions {
            rebuild_image: true,
            is_test: false,
            minimal_test_image: false,
            skip_package_restore: false,
            ..Default::default()
        };
        let restore = build_snapshot_restore_options(&base);
        assert!(!restore.rebuild_image);
        assert!(restore.skip_package_restore);
        assert!(
            !restore.minimal_test_image,
            "snapshot restore must not set minimal_test_image (which skips initialize_runtime)"
        );
    }

    #[test]
    fn test_update_rebuild_requires_explicit_confirmation() {
        let tmp = tempdir().unwrap();
        let paths = Paths::from_roots(tmp.path(), tmp.path());
        let cfg = Config::default();
        // Should return ConfirmationRequired before inspecting Docker if rebuild not confirmed?
        // Actually check_unlabeled runs if daemon reachable, or confirmation checks cleanly.
        let opts = UpdateOptions {
            rebuild_image: true,
            confirm_rebuild: false,
            ..Default::default()
        };
        let err = update(&paths, &cfg, &opts).unwrap_err();
        assert!(
            matches!(err, ArchBoatError::ConfirmationRequired(_, _))
                || matches!(err, ArchBoatError::UnmanagedResource { .. })
        );
    }

    #[test]
    fn test_verify_recreated_container_health_checks_running_and_desktop_mount() {
        let cfg = Config::default();
        assert!(verify_recreated_container_health(None, &cfg).is_err());

        let mut info = ContainerInspectInfo {
            id: "cid".to_string(),
            name: "archboat".to_string(),
            running: false,
            status: "exited".to_string(),
            image_id: "img".to_string(),
            restart_policy: "no".to_string(),
            labels: BTreeMap::new(),
            security: crate::docker::ContainerSecurityInspect::default(),
        };
        assert!(verify_recreated_container_health(Some(&info), &cfg).is_err());

        info.running = true;
        info.status = "running".to_string();
        assert!(verify_recreated_container_health(Some(&info), &cfg).is_ok());

        let mut desktop_cfg = Config::default();
        desktop_cfg.desktop.enabled = true;
        assert!(verify_recreated_container_health(Some(&info), &desktop_cfg).is_err());

        info.security.mounts.push(crate::docker::MountInspect {
            mount_type: "bind".to_string(),
            source: "/home/akash/.local/share/archboat/desktop".to_string(),
            destination: "/tmp/runtime/desktop".to_string(),
            rw: true,
        });
        assert!(verify_recreated_container_health(Some(&info), &desktop_cfg).is_ok());
    }

    #[test]
    fn test_destroy_purge_home_validates_confirmation_before_touching_state() {
        let tmp = tempdir().unwrap();
        let paths = Paths::from_roots(tmp.path(), tmp.path());
        let cfg = Config {
            container_name: "archboat-nonexistent-confirm-test".to_string(),
            home_volume: "archboat-nonexistent-home-test".to_string(),
            ..Default::default()
        };
        let state_file = runtime_state_path(&paths, &cfg.container_name);
        std::fs::create_dir_all(state_file.parent().unwrap()).unwrap();
        std::fs::write(&state_file, "{}").unwrap();

        let err = destroy(&paths, &cfg, true, Some("wrong-name"), false).unwrap_err();
        assert!(matches!(err, ArchBoatError::ConfirmationRequired(_, _)));
        assert!(
            state_file.exists(),
            "destroy --purge-home must validate confirmation before removing container or runtime state"
        );
    }
}

