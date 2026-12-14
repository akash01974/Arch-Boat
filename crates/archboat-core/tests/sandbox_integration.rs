use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use archboat_core::config::{Config, Paths, SharedFolder};
use archboat_core::docker::{inspect_container, DockerCli, GpuMode};
use archboat_core::doctor::{evaluate_container_security_checks, CheckStatus};
use archboat_core::lifecycle::{
    create, delete_managed_snapshot, destroy, exec_in_container, sandbox_reset,
    sandbox_snapshot_create, sandbox_snapshot_list, sandbox_snapshot_restore,
    select_snapshots_to_prune, start, CreateOptions, StartOptions,
};
use archboat_core::security::{probe_host_security_support, NetworkMode, OperatingMode};
use archboat_core::session::{detect_host_session, HostSession, SessionType};
use tempfile::tempdir;

struct SandboxTestCleanupGuard {
    paths: Paths,
    cfg: Config,
}

impl Drop for SandboxTestCleanupGuard {
    fn drop(&mut self) {
        let _ = destroy(
            &self.paths,
            &self.cfg,
            true,
            Some(&self.cfg.home_volume),
            true,
        );
        for role in ["test-snapshot", "test-sandbox-snapshot"] {
            if let Ok(snaps) =
                archboat_core::docker::list_managed_snapshots(&self.cfg.container_name, role)
            {
                for snap_id in
                    select_snapshots_to_prune(&snaps, &self.cfg.container_name, role, 0)
                {
                    let _ = delete_managed_snapshot(&snap_id, &self.cfg.container_name, true);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires Docker daemon and archboat:latest image"]
fn test_hardened_mode_isolation_gpu_audio_snapshots_and_reset() {
    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let host_share = tmp.path().join("host_share");
    std::fs::create_dir_all(&host_share).unwrap();

    // Use real host session sockets/DRI if available, else fall back to synthetic sockets.
    let real_session = detect_host_session();
    let rt = tmp.path().join("rt");
    let pulse_dir = rt.join("pulse");
    std::fs::create_dir_all(&pulse_dir).unwrap();
    let wl_sock = rt.join("wayland-sb-it");
    let ps_sock = pulse_dir.join("native");
    let _wl_listener = UnixListener::bind(&wl_sock).unwrap();
    let _ps_listener = UnixListener::bind(&ps_sock).unwrap();

    let session = if real_session.wayland_socket_exists && real_session.pulse_socket_exists {
        real_session
    } else {
        HostSession {
            session_type: SessionType::Wayland,
            desktop: Some("Hyprland".to_string()),
            runtime_dir: Some(rt),
            wayland_display: Some("wayland-sb-it".to_string()),
            wayland_socket: Some(wl_sock),
            wayland_socket_exists: true,
            display: None,
            x11_socket: None,
            x11_socket_exists: false,
            xauthority: None,
            pulse_socket: Some(ps_sock),
            pulse_socket_exists: true,
            dri_devices: real_session.dri_devices,
            graphical_session_active: Some(true),
        }
    };

    let pid = std::process::id();
    let mut cfg = Config {
        container_name: format!("archboat-it-sb-{pid}"),
        home_volume: format!("archboat-it-sb-home-{pid}"),
        image_name: "archboat:latest".to_string(),
        mode: OperatingMode::Hardened,
        // Configure a shared folder to verify Hardened Mode refuses to mount it!
        shared_folders: vec![SharedFolder {
            host_path: host_share.clone(),
            container_path: PathBuf::from("/home/dev/host_share"),
            read_only: false,
        }],
        ..Default::default()
    };
    cfg.sandbox.network = NetworkMode::Disabled;
    cfg.sandbox.read_only_rootfs = true;

    let _guard = SandboxTestCleanupGuard {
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

    // 1. Inspect security posture via doctor evaluator
    let info = inspect_container(&cfg.container_name).unwrap().unwrap();
    let host_home = std::env::var_os("HOME").map(PathBuf::from);
    let checks = evaluate_container_security_checks(
        &cfg,
        Some(&info),
        host_home.as_deref(),
        probe_host_security_support(),
    );
    for chk in &checks {
        assert_ne!(
            chk.status,
            CheckStatus::Fail,
            "security check '{}' failed: {}",
            chk.id,
            chk.summary
        );
    }
    assert!(info.security.readonly_rootfs);
    assert_eq!(info.security.network_mode, "none");
    assert!(!info.security.mounts.iter().any(|m| m.source == host_share.to_string_lossy()));

    // 2. Verify read-only rootfs, writable /home/dev + /tmp, and disabled network inside container
    let rc_ro = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &["sh".to_string(), "-c".to_string(), "! touch /usr/ro_probe 2>/dev/null".to_string()],
    )
    .unwrap();
    assert_eq!(rc_ro, 0, "expected /usr to be read-only");

    let rc_persist = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &[
            "sh".to_string(),
            "-c".to_string(),
            "echo keep_me > /home/dev/persist.txt && echo tmp_ok > /tmp/work.txt".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(rc_persist, 0);

    let rc_net = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &[
            "sh".to_string(),
            "-c".to_string(),
            "! curl -fsSL --max-time 2 https://archlinux.org >/dev/null 2>&1".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(rc_net, 0, "expected network to be disabled");

    // 3. Verify Intel + NVIDIA prime + PipeWire audio work in Hardened Mode (when host has them)
    if session.display.is_some() {
        let rc_glx = exec_in_container(
            &paths,
            &cfg,
            false,
            false,
            &start_opts,
            &["glxinfo".to_string(), "-B".to_string()],
        )
        .unwrap();
        assert_eq!(rc_glx, 0);
        if info.labels.get("archboat.gpu_mode").map(String::as_str) == Some(GpuMode::Nvidia.as_str()) {
            let rc_prime = exec_in_container(
                &paths,
                &cfg,
                true,
                false,
                &start_opts,
                &["glxinfo".to_string(), "-B".to_string()],
            )
            .unwrap();
            assert_eq!(rc_prime, 0);
        }
    }
    if session.pulse_socket_exists {
        let rc_pactl = exec_in_container(
            &paths,
            &cfg,
            false,
            false,
            &start_opts,
            &["pactl".to_string(), "info".to_string()],
        )
        .unwrap();
        assert_eq!(rc_pactl, 0);
    }

    // 4. Test writable rootfs snapshot create/restore + disposable reset preserving /home/dev
    cfg.sandbox.read_only_rootfs = false;
    sandbox_reset(&paths, &cfg, false, None, &create_opts).unwrap();
    start(&paths, &cfg, &start_opts).unwrap();

    DockerCli::run_capture(&[
        "exec".to_string(),
        "-u".to_string(),
        "0".to_string(),
        cfg.container_name.clone(),
        "sh".to_string(),
        "-c".to_string(),
        "echo snap_state > /opt/sb_marker".to_string(),
    ])
    .unwrap();

    let snap = sandbox_snapshot_create(&paths, &cfg, "clean-sb", true).unwrap();
    assert_eq!(snap.name, "clean-sb");
    assert!(sandbox_snapshot_list(&cfg, true)
        .unwrap()
        .iter()
        .any(|s| s.name == "clean-sb"));

    // Mutate rootfs, then restore snapshot
    DockerCli::run_capture(&[
        "exec".to_string(),
        "-u".to_string(),
        "0".to_string(),
        cfg.container_name.clone(),
        "rm".to_string(),
        "-f".to_string(),
        "/opt/sb_marker".to_string(),
    ])
    .unwrap();
    sandbox_snapshot_restore(&paths, &cfg, "clean-sb", &create_opts).unwrap();
    start(&paths, &cfg, &start_opts).unwrap();

    let rc_snap_marker = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &["test".to_string(), "-f".to_string(), "/opt/sb_marker".to_string()],
    )
    .unwrap();
    assert_eq!(rc_snap_marker, 0, "snapshot restore must restore /opt/sb_marker");

    // Disposable reset to clean base image -> /opt/sb_marker gone, /home/dev/persist.txt preserved!
    sandbox_reset(&paths, &cfg, false, None, &create_opts).unwrap();
    start(&paths, &cfg, &start_opts).unwrap();
    let rc_after_reset = exec_in_container(
        &paths,
        &cfg,
        false,
        false,
        &start_opts,
        &[
            "sh".to_string(),
            "-c".to_string(),
            "test ! -e /opt/sb_marker && grep -q keep_me /home/dev/persist.txt".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(
        rc_after_reset, 0,
        "reset must clean rootfs while preserving /home/dev/persist.txt"
    );
}
