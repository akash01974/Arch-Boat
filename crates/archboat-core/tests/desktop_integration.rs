use std::os::unix::net::UnixListener;
use std::process::Command;

use archboat_core::config::{Config, Paths};
use archboat_core::desktop::{launch_app, list_container_apps};
use archboat_core::docker::inspect_container;
use archboat_core::lifecycle::{
    create, delete_managed_snapshot, destroy, select_snapshots_to_prune, start, stop,
    CreateOptions, StartOptions,
};
use archboat_core::logs::read_recent_logs;
use archboat_core::packages::{install_pacman, remove_pacman};
use archboat_core::session::{HostSession, SessionType};
use tempfile::tempdir;

struct DeskTestCleanupGuard {
    paths: Paths,
    cfg: Config,
}

impl Drop for DeskTestCleanupGuard {
    fn drop(&mut self) {
        let _ = destroy(
            &self.paths,
            &self.cfg,
            true,
            Some(&self.cfg.home_volume),
            true,
        );
        if let Ok(snaps) =
            archboat_core::docker::list_managed_snapshots(&self.cfg.container_name, "test-snapshot")
        {
            for snap_id in
                select_snapshots_to_prune(&snaps, &self.cfg.container_name, "test-snapshot", 0)
            {
                let _ = delete_managed_snapshot(&snap_id, &self.cfg.container_name, true);
            }
        }
    }
}

#[test]
#[ignore = "requires Docker daemon, archboat:latest image, and network access"]
fn test_desktop_export_launch_from_stopped_and_cleanup() {
    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let rt = tmp.path().join("rt");
    let pulse_dir = rt.join("pulse");
    std::fs::create_dir_all(&pulse_dir).unwrap();
    let wl_sock = rt.join("wayland-desk-it");
    let ps_sock = pulse_dir.join("native");
    let _wl_listener = UnixListener::bind(&wl_sock).unwrap();
    let _ps_listener = UnixListener::bind(&ps_sock).unwrap();

    let session = HostSession {
        session_type: SessionType::Wayland,
        desktop: Some("Hyprland".to_string()),
        runtime_dir: Some(rt),
        wayland_display: Some("wayland-desk-it".to_string()),
        wayland_socket: Some(wl_sock),
        wayland_socket_exists: true,
        display: None,
        x11_socket: None,
        x11_socket_exists: false,
        xauthority: None,
        pulse_socket: Some(ps_sock),
        pulse_socket_exists: true,
        dri_devices: Vec::new(),
        graphical_session_active: Some(true),
    };

    let pid = std::process::id();
    let cfg = Config {
        container_name: format!("archboat-it-desk-{pid}"),
        home_volume: format!("archboat-it-desk-home-{pid}"),
        image_name: "archboat:latest".to_string(),
        ..Default::default()
    };
    cfg.save(&paths.config_file).unwrap();

    let _guard = DeskTestCleanupGuard {
        paths: paths.clone(),
        cfg: cfg.clone(),
    };

    let create_opts = CreateOptions {
        rebuild_image: false,
        is_test: true,
        minimal_test_image: false,
        session_override: Some(session.clone()),
        ..Default::default()
    };
    create(&paths, &cfg, &create_opts).unwrap();

    let start_opts = StartOptions {
        is_test: true,
        headless_menu: true,
        session_override: Some(session.clone()),
        ..Default::default()
    };
    start(&paths, &cfg, &start_opts).unwrap();

    // Create an unmanaged .desktop file that must NEVER be deleted by ArchBoat.
    std::fs::create_dir_all(&paths.applications_dir).unwrap();
    let unmanaged_desktop = paths.applications_dir.join("archboat-custom.desktop");
    std::fs::write(
        &unmanaged_desktop,
        "[Desktop Entry]\nType=Application\nName=Custom\nExec=/usr/bin/true\n",
    )
    .unwrap();

    // 1. Install `galculator` (small GUI app shipping galculator.desktop + icon) -> triggers auto-export.
    install_pacman(&paths, &cfg, &["galculator".to_string()]).unwrap();
    let apps = list_container_apps(&paths, &cfg).unwrap();
    assert!(apps.iter().any(|a| a.app_id == "galculator" && a.exported));

    let exported_desktop = paths.applications_dir.join("archboat-galculator.desktop");
    assert!(
        exported_desktop.exists(),
        "expected archboat-galculator.desktop to be auto-exported"
    );
    let content = std::fs::read_to_string(&exported_desktop).unwrap();
    assert!(content.contains("X-ArchBoat-Managed=true"));

    if let Ok(out) = Command::new("desktop-file-validate")
        .arg(&exported_desktop)
        .output()
    {
        assert!(
            out.status.success(),
            "desktop-file-validate failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // 2. Stop container, then test `launch_app` auto-starts container and launches cleanly.
    stop(&cfg, true).unwrap();
    assert!(!inspect_container(&cfg.container_name).unwrap().unwrap().running);

    launch_app(
        &paths,
        &cfg,
        "galculator",
        false,
        &["--version".to_string()],
        &start_opts,
    )
    .unwrap();
    assert!(inspect_container(&cfg.container_name).unwrap().unwrap().running);

    // 3. Test launch failure on nonexistent app-id writes error to archboat.log.
    assert!(launch_app(&paths, &cfg, "nonexistent-app", false, &[], &start_opts).is_err());
    let logs = read_recent_logs(&paths.logs_dir, 20).unwrap();
    assert!(logs.iter().any(|l| l.contains("ERROR") && l.contains("nonexistent-app")));

    // 4. Uninstall `galculator` -> managed desktop entry removed, unmanaged left intact.
    remove_pacman(&paths, &cfg, &["galculator".to_string()]).unwrap();
    assert!(
        !exported_desktop.exists(),
        "managed archboat-galculator.desktop should be removed"
    );
    assert!(unmanaged_desktop.exists(), "unmanaged archboat-custom.desktop must remain");
}
