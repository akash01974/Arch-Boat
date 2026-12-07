use std::path::PathBuf;
use std::process::Command;

use archboat_core::autostart;
use archboat_core::config::{
    validate_shared_folder, Config, PackagesManifest, Paths,
};
use archboat_core::desktop::{self, ContainerApp};
use archboat_core::doctor::{run_checks, DoctorReport};
use archboat_core::lifecycle::{
    self, CreateOptions, LifecycleStatus, StartOptions, UpdateOptions,
};
use archboat_core::logs::read_recent_logs;
use archboat_core::metrics::{
    collect_container_metrics, collect_disk_metrics, ContainerMetrics, DiskMetrics,
};
use archboat_core::packages::{
    self, AurPreview, AurSearchEntry, PacmanSearchEntry, ReviewedApproval,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct MetricsSnapshot {
    pub container: Option<ContainerMetrics>,
    pub disk: DiskMetrics,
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
pub async fn get_metrics() -> Result<MetricsSnapshot, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (_paths, cfg) = load_paths_and_cfg()?;
        let container = collect_container_metrics(&cfg.container_name).unwrap_or(None);
        let disk = collect_disk_metrics(&cfg);
        Ok(MetricsSnapshot { container, disk })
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

#[tauri::command]
pub async fn save_config(cfg: Config) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (paths, _old) = load_paths_and_cfg()?;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let docker_sock = std::path::Path::new("/var/run/docker.sock");
        for folder in &cfg.shared_folders {
            validate_shared_folder(folder, &home, Some(docker_sock)).map_err(|e| e.to_string())?;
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
