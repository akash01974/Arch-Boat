pub mod commands;

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::get_doctor_report,
            commands::get_status,
            commands::get_metrics,
            commands::lifecycle_action,
            commands::list_apps,
            commands::launch_app,
            commands::toggle_app_export,
            commands::toggle_app_prime,
            commands::get_packages_manifest,
            commands::search_packages,
            commands::install_pacman,
            commands::remove_package,
            commands::preview_aur,
            commands::install_reviewed_aur,
            commands::get_logs,
            commands::get_config,
            commands::save_config,
            commands::set_autostart,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ArchBoat GUI");
}
