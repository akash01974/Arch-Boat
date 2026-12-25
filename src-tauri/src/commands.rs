use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use archboat_core::autostart;
use archboat_core::config::{
    validate_shared_folder, Config, PackagesManifest, Paths,
};
use archboat_core::desktop::{self, ContainerApp};
use archboat_core::desktop_session::{self, DesktopStatus};
use archboat_core::doctor::{run_checks, DoctorReport};
use archboat_core::lifecycle::{
    self, CreateOptions, LifecycleStatus, SandboxSnapshotInfo, StartOptions, UpdateOptions,
};
use archboat_core::logs::read_recent_logs;
use archboat_core::metrics::{
    collect_container_metrics, collect_disk_metrics, ContainerMetrics, DiskMetrics,
};
use archboat_core::packages::{
    self, AurPreview, AurSearchEntry, PacmanSearchEntry, ReviewedApproval,
};
use archboat_core::security::{validate_sandbox_config, OperatingMode, SandboxConfig};
use serde::Serialize;
use tauri::ipc::Channel;

#[derive(Debug, Clone, Serialize)]
pub struct SetupProgress {
    pub phase: String,
    pub message: String,
    pub percent: u8,
}

use crate::desktop_bridge::{self, DesktopBridgeState};

#[derive(Debug, Serialize)]
pub struct MetricsSnapshot {
    pub container: Option<ContainerMetrics>,
    pub disk: Option<DiskMetrics>,
}

#[derive(Debug, Serialize)]
pub struct PackageSearchResponse {
    pub pacman: Vec<PacmanSearchEntry>,
    pub aur: Vec<AurSearchEntry>,
}

fn load_paths_and_cfg() -> Result<(Paths, Config), String> {
    let paths = Paths::from_env().map_err(|e| e.to_string())?;
    let cfg = Config::load_or_default(&paths.config_file).map_err(|e| e.to_string())?;
    Ok((paths, cfg))
}

fn resolve_archboat_cli_bin() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("archboat");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    PathBuf::from("archboat")
}

#[tauri::command]
pub async fn get_doctor_report() -> Result<DoctorReport, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, _cfg) = load_paths_and_cfg()?;
        Ok(run_checks(&paths))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_status() -> Result<LifecycleStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::status(&paths, &cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_metrics(include_disk: Option<bool>) -> Result<MetricsSnapshot, String> {
    let want_disk = include_disk.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        let (_paths, cfg) = load_paths_and_cfg()?;
        let container = collect_container_metrics(&cfg.container_name).unwrap_or(None);
        let disk = want_disk.then(|| collect_disk_metrics(&cfg));
        Ok(MetricsSnapshot { container, disk })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn setup_create(
    memory_limit: String,
    cpus: Option<f64>,
    mode: OperatingMode,
    restore_packages: Option<bool>,
    on_progress: Channel<SetupProgress>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        let _ = on_progress.send(SetupProgress {
            phase: "config".into(),
            message: "Saving initial configuration...".into(),
            percent: 10,
        });
        cfg.memory_limit = archboat_core::config::normalize_memory_limit(&memory_limit);
        cfg.shm_size = archboat_core::config::normalize_memory_limit(&cfg.shm_size);
        cfg.cpus = cpus.filter(|v| v.is_finite() && *v > 0.0);
        cfg.mode = mode;
        if mode.is_sandbox() {
            let preset = if mode == OperatingMode::Isolated {
                SandboxConfig::isolated_default()
            } else {
                SandboxConfig::default()
            };
            cfg.sandbox = SandboxConfig {
                memory_limit: cfg.memory_limit.clone(),
                cpus: cfg.cpus,
                ..preset
            };
            validate_sandbox_config(&cfg.sandbox).map_err(|e| e.to_string())?;
        }
        cfg.save(&paths.config_file).map_err(|e| e.to_string())?;

        let _ = on_progress.send(SetupProgress {
            phase: "doctor".into(),
            message: "Checking host environment...".into(),
            percent: 25,
        });
        let report = run_checks(&paths);
        let blocking = report.checks.iter().any(|c| {
            c.status == archboat_core::doctor::CheckStatus::Fail
                && !(mode == OperatingMode::Isolated && matches!(c.id.as_str(), "display" | "audio" | "gpu" | "graphical_session"))
        });
        if blocking {
            return Err("Host checks have failures. Fix the failing items above, then retry.".to_string());
        }

        let _ = on_progress.send(SetupProgress {
            phase: "create".into(),
            message: "Preparing container image...".into(),
            percent: 30,
        });
        let report_build = |raw: String| {
            if let Some(rest) = raw.strip_prefix("__PHASE__|") {
                let mut parts = rest.splitn(3, '|');
                if let (Some(pct), Some(phase), Some(msg)) = (parts.next(), parts.next(), parts.next()) {
                    if let Ok(percent) = pct.parse::<u8>() {
                        let _ = on_progress.send(SetupProgress {
                            phase: phase.into(),
                            message: msg.into(),
                            percent,
                        });
                        return;
                    }
                }
            }
            let _ = on_progress.send(SetupProgress { phase: "build".into(), message: raw, percent: 40 });
        };
        let create_opts = CreateOptions {
            skip_package_restore: !restore_packages.unwrap_or(false),
            ..Default::default()
        };
        lifecycle::create_with_progress(&paths, &cfg, &create_opts, Some(&report_build))
            .map_err(|e| e.to_string())?;

        let _ = on_progress.send(SetupProgress {
            phase: "verify".into(),
            message: "Verifying container status...".into(),
            percent: 90,
        });
        let st = lifecycle::status(&paths, &cfg).map_err(|e| e.to_string())?;
        if !st.container_exists {
            return Err("Container creation finished but container was not found.".to_string());
        }

        let _ = on_progress.send(SetupProgress {
            phase: "done".into(),
            message: format!("Container '{}' is ready.", cfg.container_name),
            percent: 100,
        });
        Ok(format!("Created container '{}'.", cfg.container_name))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn apply_config_and_recreate(
    bridge: tauri::State<'_, DesktopBridgeState>,
    cfg: Config,
    confirm_sensitive: bool,
    confirm_name: String,
) -> Result<String, String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, old) = load_paths_and_cfg()?;
        if confirm_name.trim() != old.container_name {
            return Err(format!(
                "Type '{}' to confirm recreate.",
                old.container_name
            ));
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let docker_sock = std::path::Path::new("/var/run/docker.sock");
        let mut sensitive: Vec<String> = Vec::new();
        for folder in &cfg.shared_folders {
            let v = validate_shared_folder(folder, &home, Some(docker_sock)).map_err(|e| e.to_string())?;
            if let Some(w) = v.sensitive_warning {
                sensitive.push(w);
            }
        }
        if !sensitive.is_empty() && !confirm_sensitive {
            return Err(format!(
                "SENSITIVE_FOLDERS|{}",
                sensitive.join(" || ")
            ));
        }
        // keep identity fields stable
        let mut next = cfg;
        next.container_name = old.container_name.clone();
        next.image_name = old.image_name.clone();
        next.home_volume = old.home_volume.clone();
        next.memory_limit = archboat_core::config::normalize_memory_limit(&next.memory_limit);
        next.shm_size = archboat_core::config::normalize_memory_limit(&next.shm_size);
        next.sandbox.memory_limit = archboat_core::config::normalize_memory_limit(&next.sandbox.memory_limit);
        next.app_scale_percent = archboat_core::config::normalize_app_scale(next.app_scale_percent);
        next.desktop.scale_percent = archboat_core::config::normalize_display_scale(next.desktop.scale_percent);
        if next.mode.is_sandbox() {
            validate_sandbox_config(&next.sandbox).map_err(|e| e.to_string())?;
        }
        desktop_session::validate_desktop_selection(&next).map_err(|e| e.to_string())?;
        next.save(&paths.config_file).map_err(|e| e.to_string())?;

        // Disconnect any active VNC session cleanly before stopping/recreating the container.
        desktop_bridge::disconnect(&bridge_state);

        // Apply by restarting/reconciling (preserves rootfs via snapshot+rollback), not reset-to-base.
        let opts = StartOptions { restart_if_stale: true, ..Default::default() };
        lifecycle::start(&paths, &next, &opts).map_err(|e| e.to_string())?;
        Ok(format!(
            "Applied config and recreated '{}' if needed (rootfs preserved via snapshot, /home/dev preserved).",
            next.container_name
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn lifecycle_action(
    action: String,
    confirm_name: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        match action.as_str() {
            "create" => {
                lifecycle::create(&paths, &cfg, &CreateOptions::default())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Created container '{}'.", cfg.container_name))
            }
            "start" => {
                lifecycle::start(&paths, &cfg, &StartOptions::default())
                    .map_err(|e| e.to_string())?;
                Ok(format!("Container '{}' is running.", cfg.container_name))
            }
            "stop" => {
                lifecycle::stop(&cfg, false).map_err(|e| e.to_string())?;
                Ok(format!("Container '{}' stopped.", cfg.container_name))
            }
            "update" => {
                lifecycle::update(&paths, &cfg, &UpdateOptions::default())
                    .map_err(|e| e.to_string())?;
                Ok("Container packages updated.".to_string())
            }
            "rebuild" => {
                lifecycle::update(
                    &paths,
                    &cfg,
                    &UpdateOptions {
                        rebuild_image: true,
                        confirm_rebuild: true,
                        ..Default::default()
                    },
                )
                .map_err(|e| e.to_string())?;
                Ok("Container rebuilt from fresh base image.".to_string())
            }
            "destroy" => {
                let purge = confirm_name.is_some();
                lifecycle::destroy(&paths, &cfg, purge, confirm_name.as_deref(), false)
                    .map_err(|e| e.to_string())?;
                Ok(format!("Destroyed container '{}'.", cfg.container_name))
            }
            "enter" => {
                let cli_bin = resolve_archboat_cli_bin();
                for term in ["kitty", "alacritty", "foot", "wezterm", "gnome-terminal", "xterm"] {
                    let mut cmd = Command::new(term);
                    match term {
                        "gnome-terminal" => {
                            cmd.arg("--").arg(&cli_bin).arg("enter");
                        }
                        "wezterm" => {
                            cmd.arg("start").arg("--").arg(&cli_bin).arg("enter");
                        }
                        _ => {
                            cmd.arg("-e").arg(&cli_bin).arg("enter");
                        }
                    }
                    if cmd.spawn().is_ok() {
                        return Ok(format!("Opened {term} running archboat enter."));
                    }
                }
                Err("No supported terminal emulator found on host (tried kitty, alacritty, foot, wezterm, gnome-terminal, xterm).".to_string())
            }
            other => Err(format!("Unknown lifecycle action '{other}'")),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_apps() -> Result<Vec<ContainerApp>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
        desktop::list_container_apps(&paths, &cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn launch_app(app_id: String, prime: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        let opts = StartOptions {
            headless_menu: true,
            ..Default::default()
        };
        desktop::launch_app(&paths, &cfg, &app_id, prime, &[], &opts).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn toggle_app_export(app_id: String, exported: bool) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        if exported {
            lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
            let bin = resolve_archboat_cli_bin();
            desktop::export_app(&paths, &mut cfg, &app_id, &bin).map_err(|e| e.to_string())?;
            Ok(true)
        } else {
            desktop::unexport_app(&paths, &mut cfg, &app_id).map_err(|e| e.to_string())?;
            Ok(false)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn toggle_app_prime(app_id: String, prime: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        let clean_id = desktop::sanitize_app_id(&app_id).map_err(|e| e.to_string())?;
        cfg.prime_apps.insert(clean_id.clone(), prime);
        cfg.save(&paths.config_file).map_err(|e| e.to_string())?;
        if cfg.exported_apps.contains(&clean_id) {
            let bin = resolve_archboat_cli_bin();
            let _ = desktop::export_app(&paths, &mut cfg, &clean_id, &bin);
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_custom_apps() -> Result<Vec<desktop::CustomApp>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, _cfg) = load_paths_and_cfg()?;
        Ok(desktop::list_custom_apps(&paths))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn upsert_custom_app(app: desktop::CustomApp) -> Result<desktop::CustomApp, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, _cfg) = load_paths_and_cfg()?;
        desktop::upsert_custom_app(&paths, app).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn remove_custom_app(app_id: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, _cfg) = load_paths_and_cfg()?;
        desktop::remove_custom_app(&paths, &app_id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn launch_custom_app(app_id: String, prime: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        let opts = StartOptions {
            headless_menu: true,
            ..Default::default()
        };
        desktop::launch_custom_app(&paths, &cfg, &app_id, prime, &[], &opts).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_packages_manifest() -> Result<PackagesManifest, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, cfg) = load_paths_and_cfg()?;
        if lifecycle::start(&paths, &cfg, &StartOptions::default()).is_ok() {
            if let Ok(m) = packages::sync_manifest_from_container(&paths, &cfg) {
                return Ok(m);
            }
        }
        PackagesManifest::load_or_default(&paths.packages_file).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn search_packages(query: String, aur: bool) -> Result<PackageSearchResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        if aur {
            let aur_res = packages::search_aur(&query).map_err(|e| e.to_string())?;
            Ok(PackageSearchResponse {
                pacman: Vec::new(),
                aur: aur_res,
            })
        } else {
            lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
            let pac_res = packages::search_pacman(&cfg, &query).map_err(|e| e.to_string())?;
            Ok(PackageSearchResponse {
                pacman: pac_res,
                aur: Vec::new(),
            })
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn install_pacman(pkgs: Vec<String>) -> Result<PackagesManifest, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
        packages::install_pacman(&paths, &cfg, &pkgs).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn remove_package(pkgs: Vec<String>) -> Result<PackagesManifest, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
        packages::remove_pacman(&paths, &cfg, &pkgs).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn preview_aur(pkgname: String) -> Result<AurPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
        packages::fetch_aur_preview(&cfg, &pkgname).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn install_reviewed_aur(preview: AurPreview) -> Result<PackagesManifest, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::start(&paths, &cfg, &StartOptions::default()).map_err(|e| e.to_string())?;
        let approval = ReviewedApproval::confirm_explicitly();
        packages::build_reviewed_aur(&paths, &cfg, &preview, &approval).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_logs(lines: usize) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, _cfg) = load_paths_and_cfg()?;
        read_recent_logs(&paths.logs_dir, lines).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_config() -> Result<Config, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (_paths, cfg) = load_paths_and_cfg()?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Serialize)]
pub struct HostResources {
    pub total_ram_gb: u32,
    pub cpu_cores: u32,
}

#[derive(Debug, Serialize)]
pub struct QuickFolder {
    pub label: String,
    pub host_path: String,
    pub container_path: String,
    pub exists: bool,
}

#[tauri::command]
pub async fn get_host_resources() -> Result<HostResources, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4);
        let total_ram_gb = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|content| {
                content.lines().find_map(|line| {
                    let rest = line.strip_prefix("MemTotal:")?;
                    let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                    Some(((kb as f64) / (1024.0 * 1024.0)).ceil().max(1.0) as u32)
                })
            })
            .unwrap_or(16);
        Ok(HostResources {
            total_ram_gb,
            cpu_cores,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_quick_folders() -> Result<Vec<QuickFolder>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let presets = ["Downloads", "Documents", "Projects", "Pictures"];
        let mut items = Vec::with_capacity(presets.len());
        for name in presets {
            let host = home.join(name);
            let resolved = std::fs::canonicalize(&host).unwrap_or_else(|_| host.clone());
            items.push(QuickFolder {
                label: name.to_string(),
                host_path: resolved.to_string_lossy().to_string(),
                container_path: format!("/home/dev/{name}"),
                exists: host.is_dir(),
            });
        }
        Ok(items)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn save_config(mut cfg: Config) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, old) = load_paths_and_cfg()?;
        cfg.memory_limit = archboat_core::config::normalize_memory_limit(&cfg.memory_limit);
        cfg.shm_size = archboat_core::config::normalize_memory_limit(&cfg.shm_size);
        cfg.sandbox.memory_limit = archboat_core::config::normalize_memory_limit(&cfg.sandbox.memory_limit);
        cfg.app_scale_percent = archboat_core::config::normalize_app_scale(cfg.app_scale_percent);
        cfg.desktop.scale_percent = archboat_core::config::normalize_display_scale(cfg.desktop.scale_percent);
        if cfg.desktop != old.desktop {
            desktop_session::check_desktop_switch(&old, &cfg).map_err(|e| e.to_string())?;
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let docker_sock = std::path::Path::new("/var/run/docker.sock");
        for folder in &cfg.shared_folders {
            let validated = validate_shared_folder(folder, &home, Some(docker_sock)).map_err(|e| e.to_string())?;
            if validated.sensitive_warning.is_some() && (!old.shared_folders.contains(folder) || old.mode != cfg.mode) {
                return Err("Sensitive folder selected. Use Apply & Recreate to review and confirm access.".into());
            }
        }
        cfg.save(&paths.config_file).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_autostart(enabled: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        let sdir = paths
            .config_dir
            .parent()
            .unwrap_or(paths.config_dir.as_path())
            .join("systemd/user");
        let cli_bin = resolve_archboat_cli_bin();
        autostart::set_autostart(&sdir, &cli_bin, enabled, true).map_err(|e| e.to_string())?;
        cfg.autostart = enabled;
        cfg.save(&paths.config_file).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sandbox_list_snapshots() -> Result<Vec<SandboxSnapshotInfo>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (_paths, cfg) = load_paths_and_cfg()?;
        lifecycle::sandbox_snapshot_list(&cfg, false).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sandbox_create_snapshot(name: String) -> Result<SandboxSnapshotInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::sandbox_snapshot_create(&paths, &cfg, &name, false).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sandbox_restore_snapshot(name: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::sandbox_snapshot_restore(&paths, &cfg, &name, &CreateOptions::default())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sandbox_reset_env(
    purge_home: bool,
    confirm_name: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        lifecycle::sandbox_reset(
            &paths,
            &cfg,
            purge_home,
            confirm_name.as_deref(),
            &CreateOptions::default(),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn sandbox_apply_config(
    mode: OperatingMode,
    sandbox: SandboxConfig,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        validate_sandbox_config(&sandbox).map_err(|e| e.to_string())?;
        let (paths, mut cfg) = load_paths_and_cfg()?;
        cfg.mode = mode;
        cfg.sandbox = sandbox;
        cfg.save(&paths.config_file).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_status() -> Result<DesktopStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, cfg) = load_paths_and_cfg()?;
        desktop_session::desktop_status(&paths, &cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_install() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        desktop_session::install_desktop(&paths, &mut cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_uninstall(
    bridge: tauri::State<'_, DesktopBridgeState>,
) -> Result<(), String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        desktop_bridge::disconnect(&bridge_state);
        let (paths, mut cfg) = load_paths_and_cfg()?;
        desktop_session::uninstall_desktop(&paths, &mut cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_start() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (paths, cfg) = load_paths_and_cfg()?;
        desktop_session::start_desktop(&paths, &cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_stop(bridge: tauri::State<'_, DesktopBridgeState>) -> Result<(), String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        desktop_bridge::disconnect(&bridge_state);
        let (_paths, cfg) = load_paths_and_cfg()?;
        desktop_session::stop_desktop(&cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_restart(bridge: tauri::State<'_, DesktopBridgeState>) -> Result<(), String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        desktop_bridge::disconnect(&bridge_state);
        let (paths, cfg) = load_paths_and_cfg()?;
        desktop_session::restart_desktop(&paths, &cfg).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_set_resolution(resolution: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        desktop_session::set_desktop_resolution(&paths, &mut cfg, &resolution)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_set_scale(scale_percent: u16) -> Result<u16, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        desktop_session::set_desktop_scale(&paths, &mut cfg, scale_percent)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Serialize)]
pub struct PassthroughStatus {
    pub available: bool,
    pub active: bool,
}

fn query_hyprland_submap() -> Option<String> {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let out = std::process::Command::new("hyprctl")
        .arg("submap")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[tauri::command]
pub async fn desktop_passthrough_status() -> Result<PassthroughStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let Some(submap) = query_hyprland_submap() else {
            return Ok(PassthroughStatus {
                available: false,
                active: false,
            });
        };
        Ok(PassthroughStatus {
            available: true,
            active: submap == "archboat-passthrough",
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_set_passthrough(enabled: bool) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return Err("Host Hyprland session not detected.".to_string());
        }
        let lua = if enabled {
            "if archboat_set_passthrough then archboat_set_passthrough(true, false) else hl.dispatch(hl.dsp.submap('archboat-passthrough')) end"
        } else {
            "if archboat_set_passthrough then archboat_set_passthrough(false, false) else hl.dispatch(hl.dsp.submap('reset')) end"
        };
        let out = std::process::Command::new("hyprctl")
            .args(["eval", lua])
            .output()
            .map_err(|e| format!("Failed to run hyprctl: {e}"))?;
        if !out.status.success() {
            // Fallback for classic Hyprland config syntax (non-Lua)
            let target = if enabled { "archboat-passthrough" } else { "reset" };
            let fallback = std::process::Command::new("hyprctl")
                .args(["dispatch", "submap", target])
                .output()
                .map_err(|e| format!("Failed to switch Hyprland submap: {e}"))?;
            if !fallback.status.success() {
                let err = String::from_utf8_lossy(&fallback.stderr).trim().to_string();
                return Err(if err.is_empty() {
                    "Unable to toggle Hyprland keybind passthrough.".to_string()
                } else {
                    err
                });
            }
        }
        Ok(query_hyprland_submap().as_deref() == Some("archboat-passthrough"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_set_prime(use_prime: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, mut cfg) = load_paths_and_cfg()?;
        cfg.desktop.use_prime = use_prime;
        cfg.save(&paths.config_file).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_terminal() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (_, cfg) = load_paths_and_cfg()?;
        match desktop_session::exec_desktop_app(&cfg, None, None, true) {
            Ok(0) => Ok(()),
            Ok(code) => Err(format!("Terminal launch exited with status {code}")),
            Err(err) => Err(err.to_string()),
        }
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_connect(
    bridge: tauri::State<'_, DesktopBridgeState>,
    channel: tauri::ipc::Channel<tauri::ipc::Response>,
    local_cursor: bool,
) -> Result<bool, String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, cfg) = load_paths_and_cfg()?;
        desktop_bridge::connect(&bridge_state, &paths, &cfg, channel, local_cursor)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn desktop_send(
    bridge: tauri::State<'_, DesktopBridgeState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let id = request.headers().get("x-archboat-channel")
        .and_then(|value| value.to_str().ok()?.parse::<u32>().ok())
        .ok_or("Missing desktop channel")?;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("Expected binary desktop input".into());
    };
    let state = bridge.inner().clone();
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || desktop_bridge::send_bytes(&state, id, &bytes))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn desktop_acknowledge(bridge: tauri::State<'_, DesktopBridgeState>, id: u32, bytes: usize) {
    desktop_bridge::acknowledge(&bridge, id, bytes);
}

#[tauri::command]
pub async fn desktop_disconnect(
    bridge: tauri::State<'_, DesktopBridgeState>,
    id: u32,
) -> Result<(), String> {
    let bridge_state = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || desktop_bridge::disconnect_channel(&bridge_state, id))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn desktop_initial_tab() -> String {
    if std::env::args().any(|a| a == "--desktop") {
        "desktop".to_string()
    } else {
        "dashboard".to_string()
    }
}

/// Stores the pre-fullscreen windowed size so exiting fullscreen restores it cleanly.
#[derive(Default)]
pub struct WindowGeometryState {
    pub pre_fullscreen_size: Mutex<Option<tauri::PhysicalSize<u32>>>,
}

#[derive(Debug, Serialize)]
pub struct WorkAreaInfo {
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale_factor: f64,
}

/// Clamp a window inside the monitor's usable work area (excluding Hyprland panels/docks).
pub fn clamp_window_to_work_area(window: &tauri::WebviewWindow, prefer_desktop_size: bool) {
    let Ok(Some(monitor)) = window.current_monitor().or_else(|_| window.primary_monitor()) else {
        return;
    };
    let work = monitor.work_area();
    let scale = monitor.scale_factor().max(1.0);

    let current = window
        .inner_size()
        .unwrap_or(tauri::PhysicalSize::new(1060, 720));
    let (target_w, target_h) = compute_clamped_window_size(
        work.size.width,
        work.size.height,
        scale,
        current.width,
        current.height,
        prefer_desktop_size,
    );

    if target_w != current.width || target_h != current.height || prefer_desktop_size {
        let _ = window.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
            target_w, target_h,
        )));
    }
}

/// Pure sizing policy: 94% of the work area, never above the work area itself and
/// never below a small-display floor smaller than the work area.
pub(crate) fn compute_clamped_window_size(
    work_w: u32,
    work_h: u32,
    scale: f64,
    current_w: u32,
    current_h: u32,
    prefer_desktop_size: bool,
) -> (u32, u32) {
    let max_w = ((work_w as f64) * 0.94)
        .round()
        .max((820.0 * scale).min(work_w as f64))
        .min(work_w as f64) as u32;
    let max_h = ((work_h as f64) * 0.94)
        .round()
        .max((560.0 * scale).min(work_h as f64))
        .min(work_h as f64) as u32;

    let target_w = if prefer_desktop_size {
        max_w
    } else {
        current_w.min(max_w)
    };
    let target_h = if prefer_desktop_size {
        max_h
    } else {
        current_h.min(max_h)
    };
    (target_w, target_h)
}

#[tauri::command]
pub fn desktop_set_fullscreen(
    window: tauri::WebviewWindow,
    geom: tauri::State<'_, WindowGeometryState>,
    fullscreen: bool,
) -> Result<bool, String> {
    let currently_fs = window.is_fullscreen().unwrap_or(false);
    if fullscreen {
        if !currently_fs {
            if let Ok(sz) = window.inner_size() {
                if let Ok(mut guard) = geom.pre_fullscreen_size.lock() {
                    *guard = Some(sz);
                }
            }
        }
        window.set_fullscreen(true).map_err(|e| e.to_string())?;
    } else {
        window.set_fullscreen(false).map_err(|e| e.to_string())?;
        let _ = window.set_decorations(true);
        let previous = geom.pre_fullscreen_size.lock().ok().and_then(|mut s| s.take());
        if let Some(prev) = previous {
            window.set_size(tauri::Size::Physical(prev)).map_err(|e| e.to_string())?;
        } else {
            clamp_window_to_work_area(&window, false);
        }
    }
    window.is_fullscreen().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn desktop_is_fullscreen(window: tauri::WebviewWindow) -> Result<bool, String> {
    window.is_fullscreen().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn desktop_work_area(window: tauri::WebviewWindow) -> Result<WorkAreaInfo, String> {
    let monitor = window
        .current_monitor()
        .or_else(|_| window.primary_monitor())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No active monitor found".to_string())?;
    let work = monitor.work_area();
    let scale = monitor.scale_factor().max(1.0);
    Ok(WorkAreaInfo {
        logical_width: ((work.size.width as f64) / scale).round() as u32,
        logical_height: ((work.size.height as f64) / scale).round() as u32,
        scale_factor: scale,
    })
}

#[cfg(test)]
mod tests {
    use super::compute_clamped_window_size;

    #[test]
    fn small_display_never_exceeds_work_area() {
        let (w, h) = compute_clamped_window_size(800, 480, 1.0, 1060, 720, true);
        assert!(w <= 800, "width {w} exceeds small work area");
        assert!(h <= 480, "height {h} exceeds small work area");
        assert_eq!((w, h), (800, 480));
    }

    #[test]
    fn standard_display_desktop_size_fits() {
        let (w, h) = compute_clamped_window_size(1920, 1080, 1.0, 1060, 720, true);
        assert_eq!((w, h), (1805, 1015));
    }

    #[test]
    fn standard_display_keeps_smaller_current_size() {
        let (w, h) = compute_clamped_window_size(1920, 1080, 1.0, 1060, 720, false);
        assert_eq!((w, h), (1060, 720));
    }

    #[test]
    fn standard_display_clamps_oversized_current_window() {
        let (w, h) = compute_clamped_window_size(1920, 1080, 1.0, 1900, 1070, false);
        assert_eq!((w, h), (1805, 1015));
    }

    #[test]
    fn hidpi_display_clamped_within_94_percent() {
        let (work_w, work_h) = (2560u32, 1440u32);
        let (w, h) = compute_clamped_window_size(work_w, work_h, 2.0, 1060, 720, true);
        let cap_w = ((work_w as f64) * 0.94).round() as u32;
        let cap_h = ((work_h as f64) * 0.94).round() as u32;
        assert!(w <= cap_w, "width {w} above 94% cap {cap_w}");
        assert!(h <= cap_h, "height {h} above 94% cap {cap_h}");
        assert_eq!((w, h), (cap_w, cap_h));
    }
}

// Synchronous Tauri commands run on the GTK main thread. Only expose the
// regular text clipboard, never the selection made by highlighting text.
const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024;

#[tauri::command]
pub fn read_host_clipboard() -> Result<Option<String>, String> {
    let text = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).wait_for_text();
    if text.as_ref().is_some_and(|t| t.len() > MAX_CLIPBOARD_BYTES) {
        return Err("Clipboard text exceeds 1 MiB".into());
    }
    Ok(text.map(|t| t.to_string()))
}

#[tauri::command]
pub fn write_host_clipboard(text: String) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_BYTES || text.contains('\0') {
        return Err("Clipboard must contain valid text up to 1 MiB".into());
    }
    gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_text(&text);
    Ok(())
}
