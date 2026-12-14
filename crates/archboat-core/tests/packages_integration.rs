use std::os::unix::net::UnixListener;

use archboat_core::config::{Config, PackagesManifest, Paths};
use archboat_core::docker::{inspect_container, DockerCli};
use archboat_core::lifecycle::{
    create, delete_managed_snapshot, destroy, exec_in_container, select_snapshots_to_prune,
    start, CreateOptions, StartOptions,
};
use archboat_core::packages::{
    check_aur_deps_with_provides, fetch_aur_preview, install_pacman, remove_pacman, search_pacman,
    sync_manifest_from_container,
};
use archboat_core::session::{HostSession, SessionType};
use tempfile::tempdir;

struct PkgTestCleanupGuard {
    paths: Paths,
    cfg: Config,
}

impl Drop for PkgTestCleanupGuard {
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
fn test_packages_sync_restore_and_aur_preview() {
    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let rt = tmp.path().join("rt");
    let pulse_dir = rt.join("pulse");
    std::fs::create_dir_all(&pulse_dir).unwrap();
    let wl_sock = rt.join("wayland-pkg-it");
    let ps_sock = pulse_dir.join("native");
    let _wl_listener = UnixListener::bind(&wl_sock).unwrap();
    let _ps_listener = UnixListener::bind(&ps_sock).unwrap();

    let session = HostSession {
        session_type: SessionType::Wayland,
        desktop: Some("Hyprland".to_string()),
        runtime_dir: Some(rt),
        wayland_display: Some("wayland-pkg-it".to_string()),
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
        container_name: format!("archboat-it-pkg-{pid}"),
        home_volume: format!("archboat-it-pkg-home-{pid}"),
        // Reuse already-built archboat:latest; cleanup guard does NOT delete cfg.image_name.
        image_name: "archboat:latest".to_string(),
        ..Default::default()
    };

    let _guard = PkgTestCleanupGuard {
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
        session_override: Some(session.clone()),
        ..Default::default()
    };
    start(&paths, &cfg, &start_opts).unwrap();

    // 1. Search pacman
    let found = search_pacman(&cfg, "tree").unwrap();
    assert!(
        found.iter().any(|e| e.name == "tree"),
        "expected 'tree' in pacman -Ss output"
    );

    // 2. Install small repo package (`tree`) and verify packages.toml
    let manifest = install_pacman(&paths, &cfg, &["tree".to_string()]).unwrap();
    assert!(manifest.pacman.contains(&"tree".to_string()));

    // 3. Simulate manual `pacman -S` inside container (`jq`), then sync
    DockerCli::run_capture(&[
        "exec".to_string(),
        cfg.container_name.clone(),
        "sudo".to_string(),
        "pacman".to_string(),
        "-S".to_string(),
        "--needed".to_string(),
        "--noconfirm".to_string(),
        "jq".to_string(),
    ])
    .unwrap();
    let synced = sync_manifest_from_container(&paths, &cfg).unwrap();
    assert!(synced.pacman.contains(&"tree".to_string()));
    assert!(synced.pacman.contains(&"jq".to_string()));

    // 4. Destroy container (keep home + packages.toml) and recreate; verify auto-restore
    destroy(&paths, &cfg, false, None, true).unwrap();
    assert!(inspect_container(&cfg.container_name).unwrap().is_none());

    create(&paths, &cfg, &create_opts).unwrap();
    let rc_tree = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &["tree".to_string(), "--version".to_string()],
    )
    .unwrap();
    assert_eq!(rc_tree, 0);
    let rc_jq = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &["jq".to_string(), "--version".to_string()],
    )
    .unwrap();
    assert_eq!(rc_jq, 0);

    // 5. Virtual `provides` check inside container
    let deps = vec![
        "libpulse".to_string(),
        "sh".to_string(),
        "nonexistent-aur-only-dep>=1.0".to_string(),
    ];
    let dep_report = check_aur_deps_with_provides(&cfg.container_name, &deps).unwrap();
    assert!(dep_report.satisfied_installed.contains(&"libpulse".to_string()));
    assert!(dep_report.satisfied_installed.contains(&"sh".to_string()));
    assert_eq!(
        dep_report.missing_aur_deps,
        vec!["nonexistent-aur-only-dep>=1.0"]
    );

    // 6. AUR PKGBUILD preview (read-only clone + parse, no build)
    let preview = fetch_aur_preview(&cfg, "yay-bin").unwrap();
    assert_eq!(preview.pkgname, "yay-bin");
    assert!(preview.pkgbuild.contains("pkgname="));

    // 7. Remove packages and verify manifest updated
    let after_rm = remove_pacman(&paths, &cfg, &["tree".to_string(), "jq".to_string()]).unwrap();
    assert!(!after_rm.pacman.contains(&"tree".to_string()));
    assert!(!after_rm.pacman.contains(&"jq".to_string()));
    let saved = PackagesManifest::load_or_default(&paths.packages_file).unwrap();
    assert!(!saved.pacman.contains(&"tree".to_string()));
}
