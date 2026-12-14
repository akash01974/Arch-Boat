use std::process::Command;

use archboat_core::config::{Config, PackagesManifest, Paths};
use archboat_core::desktop_session::{
    build_desktop_exec_args, desktop_status, install_desktop, restart_desktop,
    set_desktop_resolution, start_desktop, stop_desktop,
};
use archboat_core::docker::{current_uid_gid, inspect_container, list_managed_snapshots};
use archboat_core::lifecycle::{
    create, delete_managed_snapshot, destroy, select_snapshots_to_prune, start, CreateOptions,
    StartOptions,
};
use archboat_core::security::{NetworkMode, OperatingMode};
use tempfile::tempdir;

struct DesktopSessionCleanupGuard {
    paths: Paths,
    cfg: Config,
}

impl Drop for DesktopSessionCleanupGuard {
    fn drop(&mut self) {
        let _ = stop_desktop(&self.cfg);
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
    }
}

fn exec_in_desktop(
    container_name: &str,
    uid: u32,
    gid: u32,
    with_display: bool,
    shell_cmd: &str,
) -> (i32, String, String) {
    let cmd = vec!["sh".to_string(), "-c".to_string(), shell_cmd.to_string()];
    let args = build_desktop_exec_args(container_name, uid, gid, false, with_display, &cmd);
    let output = Command::new("docker")
        .args(&args)
        .output()
        .expect("failed to execute docker exec");
    let code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (code, stdout, stderr)
}

#[test]
#[ignore = "requires Docker daemon, archboat:latest image, and network access"]
fn test_desktop_session_install_lifecycle_gpu_audio_persistence_and_hardened() {
    let tmp = tempdir().unwrap();
    let cfg_root = tmp.path().join("cfg");
    let data_root = tmp.path().join("data");
    let paths = Paths::from_roots(&cfg_root, &data_root);

    let pid = std::process::id();
    let mut cfg = Config {
        container_name: format!("archboat-it-xfce-{pid}"),
        home_volume: format!("archboat-it-xfce-home-{pid}"),
        image_name: "archboat:latest".to_string(),
        mode: OperatingMode::Normal,
        ..Default::default()
    };
    cfg.save(&paths.config_file).unwrap();

    let _guard = DesktopSessionCleanupGuard {
        paths: paths.clone(),
        cfg: cfg.clone(),
    };

    let create_opts = CreateOptions {
        rebuild_image: false,
        is_test: true,
        minimal_test_image: false,
        ..Default::default()
    };
    create(&paths, &cfg, &create_opts).unwrap();

    let start_opts = StartOptions {
        is_test: true,
        ..Default::default()
    };
    start(&paths, &cfg, &start_opts).unwrap();

    // 1. install_desktop installs XFCE4 + TigerVNC and writes desktop-packages.toml.
    install_desktop(&paths, &mut cfg).unwrap();
    assert!(cfg.desktop.enabled, "expected cfg.desktop.enabled == true");
    assert!(
        paths.desktop_packages_file.is_file(),
        "expected desktop-packages.toml at {}",
        paths.desktop_packages_file.display()
    );
    let manifest = PackagesManifest::load_or_default(&paths.desktop_packages_file).unwrap();
    assert!(
        manifest.pacman.iter().any(|p| p == "tigervnc"),
        "expected tigervnc in desktop-packages.toml: {:?}",
        manifest.pacman
    );
    assert!(
        manifest.pacman.iter().any(|p| p == "xfce4-session"),
        "expected xfce4-session in desktop-packages.toml: {:?}",
        manifest.pacman
    );

    // Reconcile container if enabling desktop mode changed config/mounts.
    start(
        &paths,
        &cfg,
        &StartOptions {
            restart_if_stale: true,
            is_test: true,
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Normal Mode: start_desktop, desktop_status, set_desktop_resolution, restart_desktop, stop_desktop.
    start_desktop(&paths, &cfg).unwrap();
    let st = desktop_status(&paths, &cfg).unwrap();
    assert!(st.installed, "expected installed=true");
    assert!(st.running, "expected running=true");
    assert!(st.socket_ready, "expected socket_ready=true");
    assert!(st.audio_ready, "expected audio_ready=true");
    println!(
        "[normal] initial status: resolution={}, backend={}, gpu_renderer={:?}, audio_ready={}",
        st.resolution, st.backend, st.gpu_renderer, st.audio_ready
    );

    set_desktop_resolution(&paths, &mut cfg, "1366x768").unwrap();
    assert_eq!(cfg.desktop.resolution, "1366x768");
    let st_res = desktop_status(&paths, &cfg).unwrap();
    assert_eq!(st_res.resolution, "1366x768");

    restart_desktop(&paths, &cfg).unwrap();
    let st_restarted = desktop_status(&paths, &cfg).unwrap();
    assert!(st_restarted.running, "expected running=true after restart");
    assert!(
        st_restarted.socket_ready,
        "expected socket_ready=true after restart"
    );

    // 3. Inside DISPLAY=:99: capture and print GPU & audio probes.
    let (uid, gid) = current_uid_gid();
    let (glx_code, glx_out, glx_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"glxinfo -B | grep "OpenGL renderer""#,
    );
    println!("[normal] glxinfo: {}", glx_out.trim());
    assert_eq!(glx_code, 0, "glxinfo failed: {glx_err}");
    assert!(
        !glx_out.trim().is_empty(),
        "expected non-empty glxinfo OpenGL renderer"
    );

    let (vk_code, vk_out, vk_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"vulkaninfo --summary | grep deviceName"#,
    );
    println!("[normal] vulkaninfo: {}", vk_out.trim());
    assert_eq!(vk_code, 0, "vulkaninfo failed: {vk_err}");
    assert!(
        !vk_out.trim().is_empty(),
        "expected non-empty vulkaninfo deviceName"
    );

    let (pglx_code, pglx_out, pglx_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"prime glxinfo -B | grep "OpenGL renderer""#,
    );
    println!(
        "[normal] prime glxinfo (code={pglx_code}): {} {}",
        pglx_out.trim(),
        pglx_err.trim()
    );

    let (pvk_code, pvk_out, pvk_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"prime vulkaninfo --summary | grep deviceName"#,
    );
    println!(
        "[normal] prime vulkaninfo (code={pvk_code}): {} {}",
        pvk_out.trim(),
        pvk_err.trim()
    );

    let (pa_code, pa_out, pa_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"pactl info | grep "Server Name""#,
    );
    println!("[normal] pactl: {}", pa_out.trim());
    assert_eq!(pa_code, 0, "pactl info failed: {pa_err}");
    assert!(
        !pa_out.trim().is_empty(),
        "expected non-empty pactl Server Name"
    );

    // Create a persistence marker inside /home/dev/.config/xfce4 before stopping/destroying.
    let (mk_code, _, mk_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        false,
        "mkdir -p /home/dev/.config/xfce4 && echo 'archboat-xfce-persist' > /home/dev/.config/xfce4/.archboat-test-marker",
    );
    assert_eq!(mk_code, 0, "failed to create xfce4 marker: {mk_err}");

    stop_desktop(&cfg).unwrap();
    let st_stopped = desktop_status(&paths, &cfg).unwrap();
    assert!(!st_stopped.running, "expected running=false after stop");

    // 4. Persistence: destroy (container only) + create auto-restores desktop-packages.toml and preserves /home/dev/.config/xfce4 marker.
    destroy(&paths, &cfg, false, None, true).unwrap();
    assert!(
        inspect_container(&cfg.container_name).unwrap().is_none(),
        "expected container to be destroyed"
    );

    create(&paths, &cfg, &create_opts).unwrap();
    start(&paths, &cfg, &start_opts).unwrap();

    let (pkg_code, pkg_out, pkg_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        false,
        "pacman -Q tigervnc xfce4-session",
    );
    assert_eq!(
        pkg_code, 0,
        "expected desktop packages to be auto-restored after create: {pkg_err}"
    );
    println!("[persistence] restored packages:\n{}", pkg_out.trim());

    let (chk_code, chk_out, chk_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        false,
        "cat /home/dev/.config/xfce4/.archboat-test-marker",
    );
    assert_eq!(
        chk_code, 0,
        "expected /home/dev/.config/xfce4 marker to persist: {chk_err}"
    );
    assert_eq!(chk_out.trim(), "archboat-xfce-persist");

    // 5. Hardened Mode: reconcile into Hardened Mode, start_desktop, verify desktop_status, glxinfo + pactl, and stop_desktop.
    cfg.mode = OperatingMode::Hardened;
    cfg.sandbox.network = NetworkMode::Disabled;
    cfg.sandbox.read_only_rootfs = true;
    cfg.save(&paths.config_file).unwrap();

    start(
        &paths,
        &cfg,
        &StartOptions {
            is_test: true,
            restart_if_stale: true,
            ..Default::default()
        },
    )
    .unwrap();

    let hardened_info = inspect_container(&cfg.container_name).unwrap().unwrap();
    assert!(
        hardened_info.security.readonly_rootfs,
        "expected readonly_rootfs=true in Hardened Mode"
    );
    assert_eq!(
        hardened_info.security.network_mode, "none",
        "expected network_mode=none in Hardened Mode"
    );
    assert!(
        hardened_info
            .security
            .cap_drop
            .iter()
            .any(|c| c.eq_ignore_ascii_case("ALL")),
        "expected --cap-drop ALL in Hardened Mode: {:?}",
        hardened_info.security.cap_drop
    );
    assert!(
        hardened_info
            .security
            .security_opt
            .iter()
            .any(|s| s.contains("no-new-privileges")),
        "expected no-new-privileges in Hardened Mode: {:?}",
        hardened_info.security.security_opt
    );

    start_desktop(&paths, &cfg).unwrap();
    let st_hardened = desktop_status(&paths, &cfg).unwrap();
    assert!(
        st_hardened.running,
        "expected running=true in Hardened Mode"
    );
    assert!(
        st_hardened.socket_ready,
        "expected socket_ready=true in Hardened Mode"
    );
    println!(
        "[hardened] status: running={}, socket_ready={}, gpu_renderer={:?}, audio_ready={}",
        st_hardened.running,
        st_hardened.socket_ready,
        st_hardened.gpu_renderer,
        st_hardened.audio_ready
    );

    let (h_glx_code, h_glx_out, h_glx_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"glxinfo -B | grep "OpenGL renderer""#,
    );
    println!("[hardened] glxinfo: {}", h_glx_out.trim());
    assert_eq!(h_glx_code, 0, "hardened glxinfo failed: {h_glx_err}");
    assert!(!h_glx_out.trim().is_empty());

    let (h_pa_code, h_pa_out, h_pa_err) = exec_in_desktop(
        &cfg.container_name,
        uid,
        gid,
        true,
        r#"pactl info | grep "Server Name""#,
    );
    println!("[hardened] pactl: {}", h_pa_out.trim());
    assert_eq!(h_pa_code, 0, "hardened pactl info failed: {h_pa_err}");
    assert!(!h_pa_out.trim().is_empty());

    stop_desktop(&cfg).unwrap();
    let st_hardened_stopped = desktop_status(&paths, &cfg).unwrap();
    assert!(
        !st_hardened_stopped.running,
        "expected running=false after hardened stop"
    );
}
