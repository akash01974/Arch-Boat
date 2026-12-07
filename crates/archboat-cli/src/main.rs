use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use archboat_core::autostart;
use archboat_core::config::{Config, Paths};
use archboat_core::desktop;
use archboat_core::doctor::{run_checks, CheckStatus, DoctorReport};
use archboat_core::lifecycle::{
    self, CreateOptions, LifecycleStatus, StartOptions, UpdateOptions,
};
use archboat_core::logs::read_recent_logs;
use archboat_core::packages::{self, AurPreview, ReviewedApproval};
use archboat_core::ArchBoatError;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "archboat", version, about = "Manage a persistent Arch Linux desktop container")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Check Docker, GPU toolkit, display, audio, and disk readiness (read-only)
    Doctor {
        /// Output full diagnostic report as JSON
        #[arg(long)]
        json: bool,
    },
    /// Build image (if needed), create persistent volume & container, and start it
    Create {
        /// Rebuild base image from archlinux:latest before creating container
        #[arg(long)]
        rebuild: bool,
    },
    /// Start container (reconciling sockets/config safely if needed)
    Start {
        /// Wait up to 30s for live Wayland and PipeWire sockets before starting
        #[arg(long)]
        wait_for_session: bool,
        /// Allow restarting a running container if its mounted socket went stale or config changed
        #[arg(long)]
        restart_if_stale: bool,
    },
    /// Stop the ArchBoat container
    Stop,
    /// Open an interactive login shell inside the container
    Enter {
        #[arg(long)]
        restart_if_stale: bool,
    },
    /// Run a command inside the container through the shared non-shell launcher path
    Exec {
        /// Run command on NVIDIA GPU via /usr/local/bin/prime
        #[arg(long)]
        prime: bool,
        /// Run detached
        #[arg(long)]
        detached: bool,
        #[arg(long)]
        restart_if_stale: bool,
        /// Command and arguments to execute inside container
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
    /// Show container, volume, snapshot, and autostart status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Update packages inside container (or rebuild image cleanly with confirmation)
    Update {
        /// Rebuild container from fresh archlinux:latest base image (discards edits outside /home/dev)
        #[arg(long)]
        rebuild_image: bool,
        /// Confirm destructive rootfs rebuild/flattening
        #[arg(long)]
        yes_rebuild: bool,
    },
    /// Remove the container (keeps home volume unless --purge-home is passed and confirmed)
    Destroy {
        /// Also delete the persistent home volume (requires confirmation)
        #[arg(long)]
        purge_home: bool,
        /// Confirm volume deletion by passing exact volume name
        #[arg(long)]
        yes_delete_home: Option<String>,
    },
    /// Manage user systemd autostart unit (disabled by default)
    Autostart {
        #[command(subcommand)]
        action: AutostartAction,
    },
    /// Manage packages inside the ArchBoat container (pacman + reviewed AUR)
    Pkg {
        #[command(subcommand)]
        action: PkgAction,
    },
    /// Manage exported container GUI applications
    App {
        #[command(subcommand)]
        action: AppAction,
    },
    /// Launch an exported container application headlessly from host desktop menus
    Launch {
        app_id: String,
        #[arg(long)]
        prime: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// View recent ArchBoat logs
    Logs {
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
}

#[derive(Debug, Subcommand)]
enum AutostartAction {
    Enable,
    Disable,
    Status,
}

#[derive(Debug, Subcommand)]
enum PkgAction {
    /// Search official Arch repositories (or AUR with --aur)
    Search {
        #[arg(long)]
        aur: bool,
        query: String,
    },
    /// Install official repo packages (or one reviewed AUR package with --aur)
    Install {
        #[arg(long)]
        aur: bool,
        #[arg(required = true)]
        pkgs: Vec<String>,
    },
    /// Remove installed packages (-Rns)
    Remove {
        #[arg(required = true)]
        pkgs: Vec<String>,
    },
    /// Inspect an AUR package's PKGBUILD, .install script, and dependencies without building
    AurInspect { pkgname: String },
    /// Sync packages.toml from the live container's installed packages
    Sync,
    /// Restore pacman packages from packages.toml and prompt to review pending AUR packages
    Restore,
}

#[derive(Debug, Subcommand)]
enum AppAction {
    /// List GUI applications discovered inside the container
    List,
    /// Export an app to ~/.local/share/applications/archboat-<app-id>.desktop
    Export { app_id: String },
    /// Unexport a managed app and record opt-out in config.toml
    Unexport { app_id: String },
    /// Sync exported apps against installed container apps and cleanup removed entries
    Sync,
}

fn format_doctor_report(report: &DoctorReport) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(out, "ArchBoat Environment Check (read-only)\n");
    for check in &report.checks {
        let badge = match check.status {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        };
        let _ = writeln!(out, "[{badge}] {}: {}", check.name, check.summary);
        for detail in &check.details {
            let _ = writeln!(out, "       - {detail}");
        }
        if let Some(fix) = &check.fix {
            for (idx, line) in fix.lines().enumerate() {
                if idx == 0 {
                    let _ = writeln!(out, "       Fix: {line}");
                } else {
                    let _ = writeln!(out, "            {line}");
                }
            }
        }
    }
    let _ = writeln!(out, "\nSecurity Notice: {}", report.security_notice);
    out
}

fn format_lifecycle_status(st: &LifecycleStatus) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(out, "ArchBoat Status");
    let _ = writeln!(
        out,
        "  Container: {} ({})",
        if st.container_exists {
            if st.container_running { "running" } else { "stopped" }
        } else {
            "not created"
        },
        st.container_status
    );
    if let Some(rp) = &st.restart_policy {
        let _ = writeln!(out, "  Restart policy: {rp}");
    }
    if let Some(gpu) = &st.gpu_mode {
        let _ = writeln!(out, "  GPU mode: {gpu}");
    }
    let _ = writeln!(out, "  Commits: {} | Snapshots: {}", st.commit_count, st.snapshot_count);
    let _ = writeln!(
        out,
        "  Home volume: {} (managed={})",
        if st.home_volume_exists { "present" } else { "missing" },
        st.home_volume_managed
    );
    if st.needs_reconciliation {
        let _ = writeln!(out, "  Reconciliation: pending config/GPU change");
    }
    if let Some(stale) = &st.stale_mount_reason {
        let _ = writeln!(out, "  Stale mount: {stale}");
    }
    let _ = writeln!(
        out,
        "  Autostart: {}",
        if st.autostart_enabled { "enabled" } else { "disabled" }
    );
    out
}

fn doctor_exit_code(report: &DoctorReport) -> ExitCode {
    if report.has_failures {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn prompt_line(prompt: &str) -> Option<String> {
    if !io::stdin().is_terminal() {
        return None;
    }
    eprint!("{prompt}");
    let _ = io::stderr().flush();
    let mut buf = String::new();
    io::stdin().read_line(&mut buf).ok()?;
    Some(buf.trim().to_string())
}

fn systemd_user_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .map(|d| d.join("systemd/user"))
}

fn run_cli(cli: Cli) -> ExitCode {
    let paths = match Paths::from_env() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error resolving paths: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut cfg = match Config::load_or_default(&paths.config_file) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("Error loading config: {err}");
            return ExitCode::FAILURE;
        }
    };

    match cli.command {
        Commands::Doctor { json } => {
            let report = run_checks(&paths);
            if json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                print!("{}", format_doctor_report(&report));
            }
            doctor_exit_code(&report)
        }
        Commands::Create { rebuild } => {
            let opts = CreateOptions {
                rebuild_image: rebuild,
                ..Default::default()
            };
            match lifecycle::create(&paths, &cfg, &opts) {
                Ok(()) => {
                    println!(
                        "Created and started '{}'. Run `archboat enter` to open a shell.",
                        cfg.container_name
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Start {
            wait_for_session,
            restart_if_stale,
        } => {
            let mut opts = StartOptions {
                wait_for_session,
                restart_if_stale,
                ..Default::default()
            };
            match lifecycle::start(&paths, &cfg, &opts) {
                Ok(_) => {
                    println!("Container '{}' is running.", cfg.container_name);
                    ExitCode::SUCCESS
                }
                Err(ArchBoatError::ConfirmationRequired(_, msg)) => {
                    eprintln!("{msg}");
                    if let Some(ans) = prompt_line("Restart container now? [y/N]: ") {
                        if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes") {
                            opts.restart_if_stale = true;
                            if let Err(err) = lifecycle::start(&paths, &cfg, &opts) {
                                eprintln!("Error: {err}");
                                return ExitCode::FAILURE;
                            }
                            println!("Container '{}' restarted.", cfg.container_name);
                            return ExitCode::SUCCESS;
                        }
                    }
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Stop => match lifecycle::stop(&cfg, false) {
            Ok(()) => {
                println!("Container '{}' stopped.", cfg.container_name);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error: {e}");
                ExitCode::FAILURE
            }
        },
        Commands::Enter { restart_if_stale } => {
            let mut opts = StartOptions {
                restart_if_stale,
                ..Default::default()
            };
            match lifecycle::enter(&paths, &cfg, &opts) {
                Ok(code) => ExitCode::from(code as u8),
                Err(ArchBoatError::ConfirmationRequired(_, msg)) => {
                    eprintln!("{msg}");
                    if let Some(ans) = prompt_line("Restart container now? [y/N]: ") {
                        if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes") {
                            opts.restart_if_stale = true;
                            return match lifecycle::enter(&paths, &cfg, &opts) {
                                Ok(code) => ExitCode::from(code as u8),
                                Err(err) => {
                                    eprintln!("Error: {err}");
                                    ExitCode::FAILURE
                                }
                            };
                        }
                    }
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Exec {
            prime,
            detached,
            restart_if_stale,
            cmd,
        } => {
            let mut opts = StartOptions {
                restart_if_stale,
                ..Default::default()
            };
            match lifecycle::exec_in_container(&paths, &cfg, prime, detached, &opts, &cmd) {
                Ok(code) => ExitCode::from(code as u8),
                Err(ArchBoatError::ConfirmationRequired(_, msg)) => {
                    eprintln!("{msg}");
                    if let Some(ans) = prompt_line("Restart container now? [y/N]: ") {
                        if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes") {
                            opts.restart_if_stale = true;
                            return match lifecycle::exec_in_container(
                                &paths, &cfg, prime, detached, &opts, &cmd,
                            ) {
                                Ok(code) => ExitCode::from(code as u8),
                                Err(err) => {
                                    eprintln!("Error: {err}");
                                    ExitCode::FAILURE
                                }
                            };
                        }
                    }
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Status { json } => match lifecycle::status(&paths, &cfg) {
            Ok(st) => {
                if json {
                    println!("{}", serde_json::to_string_pretty(&st).unwrap());
                } else {
                    print!("{}", format_lifecycle_status(&st));
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error: {e}");
                ExitCode::FAILURE
            }
        },
        Commands::Update {
            rebuild_image,
            yes_rebuild,
        } => {
            let mut opts = UpdateOptions {
                rebuild_image,
                confirm_rebuild: yes_rebuild,
                ..Default::default()
            };
            match lifecycle::update(&paths, &cfg, &opts) {
                Ok(()) => {
                    println!("Container '{}' updated.", cfg.container_name);
                    ExitCode::SUCCESS
                }
                Err(ArchBoatError::ConfirmationRequired(_, msg)) => {
                    eprintln!("{msg}");
                    if let Some(ans) = prompt_line("Type 'REBUILD' to confirm flattening/rebuild: ") {
                        if ans == "REBUILD" {
                            opts.confirm_rebuild = true;
                            return match lifecycle::update(&paths, &cfg, &opts) {
                                Ok(()) => {
                                    println!("Container '{}' rebuilt cleanly.", cfg.container_name);
                                    ExitCode::SUCCESS
                                }
                                Err(err) => {
                                    eprintln!("Error: {err}");
                                    ExitCode::FAILURE
                                }
                            };
                        }
                    }
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Destroy {
            purge_home,
            yes_delete_home,
        } => {
            let mut confirmed = yes_delete_home;
            if purge_home && confirmed.is_none() {
                if let Some(ans) = prompt_line(&format!(
                    "Type '{}' to permanently delete the home volume (or anything else to abort): ",
                    cfg.home_volume
                )) {
                    confirmed = Some(ans);
                }
            }
            match lifecycle::destroy(&paths, &cfg, purge_home, confirmed.as_deref(), false) {
                Ok(()) => {
                    if purge_home {
                        println!(
                            "Destroyed container '{}' and volume '{}'.",
                            cfg.container_name, cfg.home_volume
                        );
                    } else {
                        println!(
                            "Destroyed container '{}' (home volume '{}' preserved).",
                            cfg.container_name, cfg.home_volume
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Autostart { action } => {
            let Some(sdir) = systemd_user_dir() else {
                eprintln!("Could not determine systemd user directory");
                return ExitCode::FAILURE;
            };
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/archboat"));
            match action {
                AutostartAction::Enable => {
                    if let Err(e) = autostart::set_autostart(&sdir, &exe, true, true) {
                        eprintln!("Error: {e}");
                        return ExitCode::FAILURE;
                    }
                    cfg.autostart = true;
                    let _ = cfg.save(&paths.config_file);
                    println!("Enabled autostart user service.");
                    ExitCode::SUCCESS
                }
                AutostartAction::Disable => {
                    if let Err(e) = autostart::set_autostart(&sdir, &exe, false, true) {
                        eprintln!("Error: {e}");
                        return ExitCode::FAILURE;
                    }
                    cfg.autostart = false;
                    let _ = cfg.save(&paths.config_file);
                    println!("Disabled autostart user service.");
                    ExitCode::SUCCESS
                }
                AutostartAction::Status => {
                    let enabled = autostart::is_autostart_enabled(&sdir);
                    println!("Autostart: {}", if enabled { "enabled" } else { "disabled" });
                    ExitCode::SUCCESS
                }
            }
        }
        Commands::Pkg { action } => handle_pkg_action(&paths, &cfg, action),
        Commands::App { action } => handle_app_action(&paths, &mut cfg, action),
        Commands::Launch {
            app_id,
            prime,
            args,
        } => {
            let opts = StartOptions {
                headless_menu: true,
                ..Default::default()
            };
            match desktop::launch_app(&paths, &cfg, &app_id, prime, &args, &opts) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("Error launching '{app_id}': {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Commands::Logs { lines } => match read_recent_logs(&paths.logs_dir, lines) {
            Ok(items) => {
                for line in items {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error reading logs: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

fn ensure_running_for_pkg(paths: &Paths, cfg: &Config) -> Result<(), ExitCode> {
    if let Err(e) = lifecycle::start(paths, cfg, &StartOptions::default()) {
        eprintln!("Error starting container: {e}");
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

fn print_aur_preview(preview: &AurPreview) {
    println!("=== AUR Package Review: {} ===", preview.pkgname);
    if !preview.dep_report.satisfied_installed.is_empty() {
        println!(
            "Satisfied (already installed): {}",
            preview.dep_report.satisfied_installed.join(", ")
        );
    }
    if !preview.dep_report.available_in_repos.is_empty() {
        println!(
            "Available in official repos (incl. virtual provides): {}",
            preview.dep_report.available_in_repos.join(", ")
        );
    }
    if !preview.dep_report.missing_aur_deps.is_empty() {
        println!(
            "MISSING AUR-only dependencies (install/review these first): {}",
            preview.dep_report.missing_aur_deps.join(", ")
        );
    }
    println!("\n--- PKGBUILD ---\n{}", preview.pkgbuild);
    if let Some(script) = &preview.install_script {
        println!("--- .install ---\n{script}");
    }
}

fn handle_aur_install_reviewed(paths: &Paths, cfg: &Config, pkgname: &str) -> ExitCode {
    let preview = match packages::fetch_aur_preview(cfg, pkgname) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Error fetching AUR preview for '{pkgname}': {e}");
            return ExitCode::FAILURE;
        }
    };
    print_aur_preview(&preview);
    if !preview.dep_report.missing_aur_deps.is_empty() {
        eprintln!(
            "Cannot build '{pkgname}' yet; missing AUR dependencies: {}",
            preview.dep_report.missing_aur_deps.join(", ")
        );
        return ExitCode::FAILURE;
    }
    if !io::stdin().is_terminal() {
        eprintln!(
            "Error: {}",
            ArchBoatError::AurReviewDeclined {
                pkgname: pkgname.to_string(),
            }
        );
        return ExitCode::FAILURE;
    }
    let answer = prompt_line("Proceed with makepkg? [y/N]: ");
    let approved = answer
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("y") || s.eq_ignore_ascii_case("yes"));
    if !approved {
        println!("Aborted AUR build for '{pkgname}'.");
        return ExitCode::FAILURE;
    }
    let token = ReviewedApproval::confirm_explicitly();
    match packages::build_reviewed_aur(paths, cfg, &preview, &token) {
        Ok(manifest) => {
            println!(
                "Installed AUR package '{pkgname}'. Manifest: {} pacman, {} aur.",
                manifest.pacman.len(),
                manifest.aur.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Error building '{pkgname}': {e}");
            ExitCode::FAILURE
        }
    }
}

fn write_stdout_line(line: &str) -> io::Result<bool> {
    let mut out = io::stdout().lock();
    match writeln!(out, "{line}") {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e),
    }
}

fn handle_app_action(paths: &Paths, cfg: &mut Config, action: AppAction) -> ExitCode {
    if let Err(code) = ensure_running_for_pkg(paths, cfg) {
        return code;
    }
    let archboat_bin =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("archboat"));
    match action {
        AppAction::List => match desktop::list_container_apps(paths, cfg) {
            Ok(apps) => {
                for app in apps {
                    let status = if app.exported { "[exported]" } else { "[not exported]" };
                    let prime = if app.prime { " [prime]" } else { "" };
                    if !matches!(
                        write_stdout_line(&format!(
                            "{} — {} {}{}",
                            app.app_id, app.entry.name, status, prime
                        )),
                        Ok(true)
                    ) {
                        break;
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error listing apps: {e}");
                ExitCode::FAILURE
            }
        },
        AppAction::Export { app_id } => match desktop::export_app(paths, cfg, &app_id, &archboat_bin) {
            Ok(path) => {
                println!("Exported '{app_id}' to {}", path.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error exporting '{app_id}': {e}");
                ExitCode::FAILURE
            }
        },
        AppAction::Unexport { app_id } => match desktop::unexport_app(paths, cfg, &app_id) {
            Ok(removed) => {
                if removed {
                    println!("Unexported '{app_id}'.");
                } else {
                    println!("No managed desktop entry found for '{app_id}'; opted out of auto-export.");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error unexporting '{app_id}': {e}");
                ExitCode::FAILURE
            }
        },
        AppAction::Sync => match desktop::cleanup_removed_exported_apps(paths, cfg) {
            Ok(removed) => {
                if removed.is_empty() {
                    println!("Exported apps are up to date.");
                } else {
                    println!("Removed stale exported apps: {}", removed.join(", "));
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error syncing exported apps: {e}");
                ExitCode::FAILURE
            }
        },
    }
}

fn handle_pkg_action(paths: &Paths, cfg: &Config, action: PkgAction) -> ExitCode {
    match action {
        PkgAction::Search { aur, query } => {
            if aur {
                match packages::search_aur(&query) {
                    Ok(entries) => {
                        for e in entries {
                            let ood = if e.out_of_date.is_some() { " [out-of-date]" } else { "" };
                            if !matches!(
                                write_stdout_line(&format!(
                                    "aur/{} {} (votes: {}){}",
                                    e.name, e.version, e.num_votes, ood
                                )),
                                Ok(true)
                            ) {
                                break;
                            }
                            if !e.description.is_empty()
                                && !matches!(
                                    write_stdout_line(&format!("    {}", e.description)),
                                    Ok(true)
                                )
                            {
                                break;
                            }
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("Error searching AUR: {e}");
                        ExitCode::FAILURE
                    }
                }
            } else {
                if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                    return code;
                }
                match packages::search_pacman(cfg, &query) {
                    Ok(entries) => {
                        for e in entries {
                            let inst = if e.installed { " [installed]" } else { "" };
                            if !matches!(
                                write_stdout_line(&format!(
                                    "{}/{} {}{}",
                                    e.repo, e.name, e.version, inst
                                )),
                                Ok(true)
                            ) {
                                break;
                            }
                            if !e.description.is_empty()
                                && !matches!(
                                    write_stdout_line(&format!("    {}", e.description)),
                                    Ok(true)
                                )
                            {
                                break;
                            }
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("Error searching pacman: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
        }
        PkgAction::Install { aur, pkgs } => {
            if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                return code;
            }
            if aur {
                if pkgs.len() != 1 {
                    eprintln!("Error: --aur accepts exactly one package at a time for PKGBUILD review.");
                    return ExitCode::FAILURE;
                }
                return handle_aur_install_reviewed(paths, cfg, &pkgs[0]);
            }
            match packages::install_pacman(paths, cfg, &pkgs) {
                Ok(manifest) => {
                    println!(
                        "Installed {}. Manifest: {} pacman, {} aur.",
                        pkgs.join(", "),
                        manifest.pacman.len(),
                        manifest.aur.len()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error installing packages: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        PkgAction::Remove { pkgs } => {
            if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                return code;
            }
            match packages::remove_pacman(paths, cfg, &pkgs) {
                Ok(manifest) => {
                    println!(
                        "Removed {}. Manifest: {} pacman, {} aur.",
                        pkgs.join(", "),
                        manifest.pacman.len(),
                        manifest.aur.len()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error removing packages: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        PkgAction::AurInspect { pkgname } => {
            if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                return code;
            }
            match packages::fetch_aur_preview(cfg, &pkgname) {
                Ok(preview) => {
                    print_aur_preview(&preview);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error inspecting AUR package '{pkgname}': {e}");
                    ExitCode::FAILURE
                }
            }
        }
        PkgAction::Sync => {
            if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                return code;
            }
            match packages::sync_manifest_from_container(paths, cfg) {
                Ok(manifest) => {
                    println!(
                        "Synced {}: {} pacman, {} aur.",
                        paths.packages_file.display(),
                        manifest.pacman.len(),
                        manifest.aur.len()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error syncing package manifest: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        PkgAction::Restore => {
            if let Err(code) = ensure_running_for_pkg(paths, cfg) {
                return code;
            }
            match packages::restore_pacman(paths, cfg) {
                Ok(report) => {
                    if report.restored_pacman.is_empty() {
                        println!("No pacman packages to restore from {}.", paths.packages_file.display());
                    } else {
                        println!("Restored pacman packages: {}", report.restored_pacman.join(", "));
                    }
                    if !report.pending_aur.is_empty() {
                        println!(
                            "Pending AUR packages requiring PKGBUILD review: {}",
                            report.pending_aur.join(", ")
                        );
                        if io::stdin().is_terminal() {
                            for pkg in &report.pending_aur {
                                let ans = prompt_line(&format!("Review AUR package '{pkg}' now? [y/N]: "));
                                if ans
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case("y") || s.eq_ignore_ascii_case("yes"))
                                {
                                    let _ = handle_aur_install_reviewed(paths, cfg, pkg);
                                }
                            }
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error restoring packages: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    run_cli(cli)
}

#[cfg(test)]
mod tests {
    use super::*;
    use archboat_core::doctor::{CheckResult, SECURITY_NOTICE};

    #[test]
    fn test_cli_parses_doctor_json_flag() {
        let cli = Cli::try_parse_from(["archboat", "doctor", "--json"]).unwrap();
        assert!(matches!(cli.command, Commands::Doctor { json: true }));
    }

    #[test]
    fn test_cli_parses_lifecycle_and_exec_subcommands() {
        let ex = Cli::try_parse_from(["archboat", "exec", "--prime", "--", "glxinfo", "-B"]).unwrap();
        match ex.command {
            Commands::Exec { prime, cmd, .. } => {
                assert!(prime);
                assert_eq!(cmd, vec!["glxinfo", "-B"]);
            }
            other => panic!("unexpected command {other:?}"),
        }

        let start = Cli::try_parse_from(["archboat", "start", "--wait-for-session"]).unwrap();
        assert!(matches!(
            start.command,
            Commands::Start {
                wait_for_session: true,
                restart_if_stale: false
            }
        ));

        let upd = Cli::try_parse_from(["archboat", "update", "--rebuild-image", "--yes-rebuild"]).unwrap();
        assert!(matches!(
            upd.command,
            Commands::Update {
                rebuild_image: true,
                yes_rebuild: true
            }
        ));
    }

    #[test]
    fn test_format_lifecycle_status_displays_key_fields() {
        let st = LifecycleStatus {
            container_exists: true,
            container_running: true,
            container_status: "running".to_string(),
            restart_policy: Some("no".to_string()),
            gpu_mode: Some("intel-only".to_string()),
            commit_count: 2,
            snapshot_count: 1,
            home_volume_exists: true,
            home_volume_managed: true,
            needs_reconciliation: false,
            stale_mount_reason: None,
            autostart_enabled: false,
        };
        let s = format_lifecycle_status(&st);
        assert!(s.contains("running"));
        assert!(s.contains("intel-only"));
        assert!(s.contains("Commits: 2"));
        assert!(s.contains("Autostart: disabled"));
    }

    #[test]
    fn test_format_doctor_report_shows_status_fixes_and_notice() {
        let report = DoctorReport {
            checks: vec![
                CheckResult {
                    id: "docker".to_string(),
                    name: "Docker Engine".to_string(),
                    status: CheckStatus::Pass,
                    summary: "Docker 29.10.1 reachable".to_string(),
                    details: vec!["Docker Root Dir: /var/lib/docker".to_string()],
                    fix: None,
                },
                CheckResult {
                    id: "gpu".to_string(),
                    name: "GPU & Container Toolkit".to_string(),
                    status: CheckStatus::Warn,
                    summary: "Missing toolkit".to_string(),
                    details: vec!["/dev/dri/card1 (Intel)".to_string()],
                    fix: Some("sudo pacman -S nvidia-container-toolkit".to_string()),
                },
            ],
            security_notice: SECURITY_NOTICE.to_string(),
            has_failures: false,
            has_warnings: true,
        };

        let rendered = format_doctor_report(&report);
        assert!(rendered.contains("[PASS] Docker Engine"));
        assert!(rendered.contains("[WARN] GPU & Container Toolkit"));
        assert!(rendered.contains("sudo pacman -S nvidia-container-toolkit"));
        assert!(rendered.contains(SECURITY_NOTICE));
    }

    #[test]
    fn test_doctor_exit_code_zero_on_warn_one_on_fail() {
        let warn_only = DoctorReport {
            checks: vec![],
            security_notice: SECURITY_NOTICE.to_string(),
            has_failures: false,
            has_warnings: true,
        };
        assert_eq!(doctor_exit_code(&warn_only), ExitCode::SUCCESS);

        let failed = DoctorReport {
            checks: vec![],
            security_notice: SECURITY_NOTICE.to_string(),
            has_failures: true,
            has_warnings: false,
        };
        assert_eq!(doctor_exit_code(&failed), ExitCode::FAILURE);
    }

    #[test]
    fn test_cli_parses_pkg_subcommands() {
        let s = Cli::try_parse_from(["archboat", "pkg", "search", "--aur", "yay"]).unwrap();
        assert!(matches!(
            s.command,
            Commands::Pkg {
                action: PkgAction::Search { aur: true, .. }
            }
        ));

        let inst = Cli::try_parse_from(["archboat", "pkg", "install", "--aur", "yay-bin"]).unwrap();
        assert!(matches!(
            inst.command,
            Commands::Pkg {
                action: PkgAction::Install { aur: true, .. }
            }
        ));

        let insp = Cli::try_parse_from(["archboat", "pkg", "aur-inspect", "yay-bin"]).unwrap();
        assert!(matches!(
            insp.command,
            Commands::Pkg {
                action: PkgAction::AurInspect { .. }
            }
        ));
    }

    #[test]
    fn test_cli_parses_app_and_launch_subcommands() {
        let exp = Cli::try_parse_from(["archboat", "app", "export", "feh"]).unwrap();
        assert!(matches!(
            exp.command,
            Commands::App {
                action: AppAction::Export { .. }
            }
        ));

        let launch = Cli::try_parse_from(["archboat", "launch", "feh", "--prime", "--", "/tmp/a.png"]).unwrap();
        match launch.command {
            Commands::Launch { app_id, prime, args } => {
                assert_eq!(app_id, "feh");
                assert!(prime);
                assert_eq!(args, vec!["/tmp/a.png"]);
            }
            other => panic!("unexpected command {other:?}"),
        }
    }
}
