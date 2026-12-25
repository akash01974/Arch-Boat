use tauri::Manager;

pub mod commands;
pub mod desktop_bridge;

pub fn run() {
    tauri::Builder::default()
        .manage(desktop_bridge::DesktopBridgeState::default())
        .manage(commands::WindowGeometryState::default())
        .setup(|app| {
            if let Some(win) = app.get_webview_window("main") {
                let prefer_desktop = std::env::args().any(|a| a == "--desktop");
                commands::clamp_window_to_work_area(&win, prefer_desktop);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(
                event,
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
            ) {
                if let Some(bridge) = window.try_state::<desktop_bridge::DesktopBridgeState>() {
                    desktop_bridge::disconnect(&bridge);
                }
                archboat_core::sandbox_proxy::stop_if_running();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_doctor_report,
            commands::get_status,
            commands::get_metrics,
            commands::setup_create,
            commands::apply_config_and_recreate,
            commands::lifecycle_action,
            commands::list_apps,
            commands::launch_app,
            commands::toggle_app_export,
            commands::toggle_app_prime,
            commands::list_custom_apps,
            commands::upsert_custom_app,
            commands::remove_custom_app,
            commands::launch_custom_app,
            commands::get_packages_manifest,
            commands::search_packages,
            commands::install_pacman,
            commands::remove_package,
            commands::preview_aur,
            commands::install_reviewed_aur,
            commands::get_logs,
            commands::get_config,
            commands::get_host_resources,
            commands::list_quick_folders,
            commands::save_config,
            commands::set_autostart,
            commands::sandbox_list_snapshots,
            commands::sandbox_create_snapshot,
            commands::sandbox_restore_snapshot,
            commands::sandbox_reset_env,
            commands::sandbox_apply_config,
            commands::read_host_clipboard,
            commands::write_host_clipboard,
            commands::desktop_status,
            commands::desktop_install,
            commands::desktop_uninstall,
            commands::desktop_start,
            commands::desktop_stop,
            commands::desktop_restart,
            commands::desktop_set_resolution,
            commands::desktop_set_scale,
            commands::desktop_passthrough_status,
            commands::desktop_set_passthrough,
            commands::desktop_set_prime,
            commands::desktop_terminal,
            commands::desktop_connect,
            commands::desktop_send,
            commands::desktop_acknowledge,
            commands::desktop_disconnect,
            commands::desktop_initial_tab,
            commands::desktop_set_fullscreen,
            commands::desktop_is_fullscreen,
            commands::desktop_work_area,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ArchBoat GUI");
}
