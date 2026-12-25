use std::os::unix::net::UnixListener;

use archboat_core::config::{Config, Paths};
use archboat_core::docker::{
    inspect_container, inspect_volume_labels, list_managed_snapshots, remove_managed_image,
    DockerCli, GpuMode, LABEL_COMMIT_COUNT, LABEL_INSTANCE, LABEL_MANAGED, LABEL_ROLE,
};
use archboat_core::lifecycle::{
    create, delete_managed_snapshot, destroy, exec_in_container, select_snapshots_to_prune,
    start, stop, CreateOptions, StartOptions,
};
use archboat_core::session::{HostSession, SessionType};
use tempfile::tempdir;

struct TestCleanupGuard {
    paths: Paths,
    cfg: Config,
}

impl Drop for TestCleanupGuard {
    fn drop(&mut self) {
        let _ = destroy(
            &self.paths,
            &self.cfg,
            true,
            Some(&self.cfg.home_volume),
            true,
        );
        if let Ok(snaps) = list_managed_snapshots(&self.cfg.container_name, "test-snapshot") {
            for snap_id in
                select_snapshots_to_prune(&snaps, &self.cfg.container_name, "test-snapshot", 0)
            {
                let _ = delete_managed_snapshot(&snap_id, &self.cfg.container_name, true);
            }
        }
        let _ = remove_managed_image(&self.cfg.image_name, Some(&self.cfg.container_name), true);
    }
}

#[test]
#[ignore = "requires Docker daemon and builds isolated test container/volume"]
fn test_lifecycle_persistence_reconcile_and_rollback() {
    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let rt = tmp.path().join("rt");
    let pulse_dir = rt.join("pulse");
    std::fs::create_dir_all(&pulse_dir).unwrap();
    let wl_sock = rt.join("wayland-it");
    let ps_sock = pulse_dir.join("native");
    let _wl_listener = UnixListener::bind(&wl_sock).unwrap();
    let _ps_listener = UnixListener::bind(&ps_sock).unwrap();

    let session = HostSession {
        session_type: SessionType::Wayland,
        desktop: Some("Hyprland".to_string()),
        runtime_dir: Some(rt),
        wayland_display: Some("wayland-it".to_string()),
        wayland_socket: Some(wl_sock),
        wayland_socket_exists: true,
        display: None,
        x11_socket: None,
        x11_socket_exists: false,
        xauthority: None,
        pulse_socket: Some(ps_sock),
        pulse_socket_exists: true,
        graphical_session_active: Some(true),
        dri_devices: vec![],
    };

    let pid = std::process::id();
    let cfg = Config {
        container_name: format!("archboat-it-{pid}"),
        image_name: format!("archboat-it-img:{pid}"),
        home_volume: format!("archboat-it-home-{pid}"),
        memory_limit: "2g".to_string(),
        shm_size: "512m".to_string(),
        ..Default::default()
    };

    let guard = TestCleanupGuard {
        paths: paths.clone(),
        cfg: cfg.clone(),
    };

    // 1. Create isolated test container + volume
    create(
        &guard.paths,
        &guard.cfg,
        &CreateOptions {
            rebuild_image: false,
            is_test: true,
            minimal_test_image: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            extra_env: vec![],
            ..Default::default()
        },
    )
    .unwrap();

    let info = inspect_container(&guard.cfg.container_name)
        .unwrap()
        .expect("container must exist");
    assert!(info.running);
    assert_eq!(info.restart_policy, "no");
    assert_eq!(
        info.labels.get(LABEL_MANAGED).map(String::as_str),
        Some("true")
    );
    assert_eq!(info.labels.get(LABEL_ROLE).map(String::as_str), Some("test"));
    assert_eq!(
        info.labels.get(LABEL_INSTANCE).map(String::as_str),
        Some(guard.cfg.container_name.as_str())
    );

    let vol_labels = inspect_volume_labels(&guard.cfg.home_volume)
        .unwrap()
        .expect("home volume must exist");
    assert_eq!(vol_labels.get(LABEL_MANAGED).map(String::as_str), Some("true"));

    // 2. Write marker file in /home/dev
    let write_rc = exec_in_container(
        &guard.paths,
        &guard.cfg,
        false,
        false,
        &StartOptions {
            is_test: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            ..Default::default()
        },
        &[
            "sh".to_string(),
            "-c".to_string(),
            "echo 'archboat-persists' > /home/dev/persist_check.txt".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(write_rc, 0);

    // 3. Stop, start, and verify destroy keeps home volume across recreate
    stop(&guard.cfg, true).unwrap();
    assert!(!inspect_container(&guard.cfg.container_name).unwrap().unwrap().running);

    start(
        &guard.paths,
        &guard.cfg,
        &StartOptions {
            is_test: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(inspect_container(&guard.cfg.container_name).unwrap().unwrap().running);

    destroy(&guard.paths, &guard.cfg, false, None, true).unwrap();
    assert!(inspect_container(&guard.cfg.container_name).unwrap().is_none());
    assert!(inspect_volume_labels(&guard.cfg.home_volume).unwrap().is_some());

    create(
        &guard.paths,
        &guard.cfg,
        &CreateOptions {
            rebuild_image: false,
            is_test: true,
            minimal_test_image: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            extra_env: vec![],
            ..Default::default()
        },
    )
    .unwrap();

    let marker = DockerCli::run_capture(&[
        "exec".to_string(),
        guard.cfg.container_name.clone(),
        "cat".to_string(),
        "/home/dev/persist_check.txt".to_string(),
    ])
    .unwrap();
    assert_eq!(marker.trim(), "archboat-persists");

    // 4. Reconcile on config change (commits snapshot 1)
    let mut cfg_reconcile = guard.cfg.clone();
    cfg_reconcile.memory_limit = "3g".to_string();
    start(
        &guard.paths,
        &cfg_reconcile,
        &StartOptions {
            is_test: true,
            restart_if_stale: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            ..Default::default()
        },
    )
    .unwrap();

    let info_after = inspect_container(&cfg_reconcile.container_name)
        .unwrap()
        .unwrap();
    assert_eq!(
        info_after.labels.get(LABEL_COMMIT_COUNT).map(String::as_str),
        Some("1")
    );
    let snaps_1 = list_managed_snapshots(&cfg_reconcile.container_name, "test-snapshot").unwrap();
    assert_eq!(snaps_1.len(), 1);

    // 5. Rollback test (Condition 6): simulate failed recreation, verify old name restored & snapshot kept
    let fail_res = start(
        &guard.paths,
        &cfg_reconcile,
        &StartOptions {
            is_test: true,
            restart_if_stale: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            force_fail_recreate_for_test: true,
            ..Default::default()
        },
    );
    assert!(fail_res.is_err());

    let restored = inspect_container(&cfg_reconcile.container_name)
        .unwrap()
        .expect("old container name must be restored after failed recreation");
    assert_eq!(
        restored.labels.get(LABEL_COMMIT_COUNT).map(String::as_str),
        Some("1")
    );
    let snaps_after_fail =
        list_managed_snapshots(&cfg_reconcile.container_name, "test-snapshot").unwrap();
    assert!(
        snaps_after_fail.len() >= 2,
        "snapshot from failed recreation must be kept, found {}",
        snaps_after_fail.len()
    );

    // Verify restored container still starts and still sees /home/dev/persist_check.txt
    start(
        &guard.paths,
        &cfg_reconcile,
        &StartOptions {
            is_test: true,
            session_override: Some(session),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            ..Default::default()
        },
    )
    .unwrap();
    let marker2 = DockerCli::run_capture(&[
        "exec".to_string(),
        cfg_reconcile.container_name.clone(),
        "cat".to_string(),
        "/home/dev/persist_check.txt".to_string(),
    ])
    .unwrap();
    assert_eq!(marker2.trim(), "archboat-persists");

    drop(guard);
    assert!(inspect_container(&cfg.container_name).unwrap().is_none());
    assert!(inspect_volume_labels(&cfg.home_volume).unwrap().is_none());
    assert!(
        list_managed_snapshots(&cfg.container_name, "test-snapshot")
            .unwrap()
            .is_empty()
    );
}

#[test]
#[ignore = "requires Docker daemon and tests --rebuild-image on isolated test-labeled resources"]
fn test_rebuild_image_flattens_snapshots_on_test_resources() {
    use archboat_core::lifecycle::{update, UpdateOptions};
    use archboat_core::ArchBoatError;

    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let rt = tmp.path().join("rt");
    let pulse_dir = rt.join("pulse");
    std::fs::create_dir_all(&pulse_dir).unwrap();
    let wl_sock = rt.join("wayland-it-reb");
    let ps_sock = pulse_dir.join("native");
    let _wl_listener = UnixListener::bind(&wl_sock).unwrap();
    let _ps_listener = UnixListener::bind(&ps_sock).unwrap();

    let session = HostSession {
        session_type: SessionType::Wayland,
        desktop: Some("Hyprland".to_string()),
        runtime_dir: Some(rt),
        wayland_display: Some("wayland-it-reb".to_string()),
        wayland_socket: Some(wl_sock),
        wayland_socket_exists: true,
        display: None,
        x11_socket: None,
        x11_socket_exists: false,
        xauthority: None,
        pulse_socket: Some(ps_sock),
        pulse_socket_exists: true,
        graphical_session_active: Some(true),
        dri_devices: vec![],
    };

    let pid = std::process::id();
    let cfg = Config {
        container_name: format!("archboat-it-reb-{pid}"),
        image_name: format!("archboat-it-reb-img:{pid}"),
        home_volume: format!("archboat-it-reb-home-{pid}"),
        memory_limit: "2g".to_string(),
        shm_size: "512m".to_string(),
        ..Default::default()
    };

    let guard = TestCleanupGuard {
        paths: paths.clone(),
        cfg: cfg.clone(),
    };

    create(
        &guard.paths,
        &guard.cfg,
        &CreateOptions {
            rebuild_image: false,
            is_test: true,
            minimal_test_image: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            extra_env: vec![],
            ..Default::default()
        },
    )
    .unwrap();

    // Trigger 1 reconciliation so a test-snapshot exists and commit_count = 1
    let mut cfg_rec = guard.cfg.clone();
    cfg_rec.memory_limit = "3g".to_string();
    start(
        &guard.paths,
        &cfg_rec,
        &StartOptions {
            is_test: true,
            restart_if_stale: true,
            session_override: Some(session.clone()),
            gpu_mode_override: Some(GpuMode::IntelOnly),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        list_managed_snapshots(&cfg_rec.container_name, "test-snapshot")
            .unwrap()
            .len(),
        1
    );

    // 1. --rebuild-image without confirm_rebuild MUST refuse
    let denied = update(
        &guard.paths,
        &cfg_rec,
        &UpdateOptions {
            rebuild_image: true,
            confirm_rebuild: false,
            is_test: true,
            session_override: Some(session.clone()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(denied, ArchBoatError::ConfirmationRequired(_, _)));

    // 2. --rebuild-image WITH confirm_rebuild rebuilds base image, resets commit_count to 0, prunes test snapshots
    update(
        &guard.paths,
        &cfg_rec,
        &UpdateOptions {
            rebuild_image: true,
            confirm_rebuild: true,
            is_test: true,
            minimal_test_image: true,
            session_override: Some(session),
            ..Default::default()
        },
    )
    .unwrap();

    let after = inspect_container(&cfg_rec.container_name).unwrap().unwrap();
    assert!(after.running);
    assert_eq!(
        after.labels.get(LABEL_COMMIT_COUNT).map(String::as_str),
        Some("0")
    );
    assert!(
        list_managed_snapshots(&cfg_rec.container_name, "test-snapshot")
            .unwrap()
            .is_empty()
    );

    drop(guard);
}
