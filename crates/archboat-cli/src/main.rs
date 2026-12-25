use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use archboat_core::autostart;
use archboat_core::config::{Config, Paths};
use archboat_core::desktop;
use archboat_core::desktop_session::{self, DesktopStatus};
use archboat_core::doctor::{run_checks, CheckStatus, DoctorReport};
use archboat_core::lifecycle::{
    self, CreateOptions, LifecycleStatus, StartOptions, UpdateOptions,
};
use archboat_core::logs::read_recent_logs;
use archboat_core::packages::{self, AurPreview, ReviewedApproval};
use archboat_core::security::{self, NetworkMode, OperatingMode};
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
    /// Manage Hardened Rough-Use Mode, network/resource limits, resets, and snapshots
    Sandbox {
        #[command(subcommand)]
        action: SandboxAction,
    },
    /// Manage the private virtual desktop session
    Desktop {
        #[command(subcommand)]
        action: DesktopAction,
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

#[derive(Debug, Subcommand)]
enum SandboxAction {
    /// Enable writable private desktop and filtered proxy
    Isolate,
    /// Keep the filtered proxy active for a headless session
    Proxy,
    /// Show current operating mode, security limits, and container security posture
    Status,
    /// Enable Hardened Rough-Use Mode (non-root, cap-drop ALL, nnp, pids/cpu/ram limits, no host mounts)
    Enable,
    /// Disable Hardened Mode (return to Normal Mode)
    Disable,
    /// Reset container rootfs to clean base image (preserves /home/dev unless --purge-home)
    Reset {
        #[arg(long)]
        purge_home: bool,
        #[arg(long)]
        yes_delete_home: Option<String>,
        #[arg(long)]
        rebuild_image: bool,
    },
    /// Manage named sandbox snapshots
    Snapshot {
        #[command(subcommand)]
        action: SnapshotAction,
    },
    /// Configure sandbox network access
    Network {
        #[command(subcommand)]
        action: NetAction,
    },
    /// View or update sandbox resource and filesystem limits
    Limits {
        #[arg(long)]
        memory: Option<String>,
        #[arg(long)]
        cpus: Option<f64>,
        #[arg(long)]
        pids: Option<u32>,
        #[arg(long)]
        readonly: Option<bool>,
    },
}

#[derive(Debug, Subcommand)]
enum SnapshotAction {
    Create { name: String },
    List,
    Restore { name: String },
}

#[derive(Debug, Subcommand)]
enum NetAction {
    Proxy,
    Enable,
    Disable,
}

#[derive(Debug, Subcommand)]
enum DesktopAction {
    /// Select a desktop. For custom X11, pass --packages a,b -- command args
    Wm {
        /// Allow the isolated container to use /dev/dri/renderD128 for nested Hyprland
        #[arg(long)]
        render_node: bool,
        #[arg(value_parser = ["xfce4","i3","openbox","bspwm","awesome","fluxbox","sway","hyprland","custom"])]
        name: String,
        #[arg(long, value_delimiter=',')]
        packages: Vec<String>,
        #[arg(last=true)]
        command: Vec<String>,
    },
    /// Install selected desktop packages inside the container
    Install {
        /// Allow recreating or restarting a stale container, closing its running applications
        #[arg(long)]
        restart_if_stale: bool,
    },
    /// Start the selected desktop session
    Start {
        /// Allow recreating or restarting a stale container, closing its running applications
        #[arg(long)]
        restart_if_stale: bool,
    },
    /// Stop the virtual desktop session
    Stop,
    /// Restart the virtual desktop session
    Restart {
        /// Allow recreating or restarting a stale container, closing its running applications
        #[arg(long)]
        restart_if_stale: bool,
    },
    /// Run an application in the private desktop (after --), optionally overriding app PRIME
    Exec {
        #[arg(long, conflicts_with="no_prime")]
        prime: bool,
        #[arg(long)]
        no_prime: bool,
        #[arg(last=true, required=true)]
        command: Vec<String>,
    },
    /// Show virtual desktop installation, runtime, GPU, and audio status
    Status,
    /// Disable desktop mode and remove desktop-packages.toml
    Uninstall,
    /// View or update the virtual desktop resolution (<W>x<H>)
    Resolution { res: Option<String> },
    /// Open the virtual desktop viewer (archboat-gui --desktop)
    Open,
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
            CheckStatus::NotApplicable => "N/A",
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

fn format_desktop_status(st: &DesktopStatus) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(out, "ArchBoat Desktop Status");
    let _ = writeln!(out, "  Installed:    {}", st.installed);
    let _ = writeln!(out, "  Manifest current: {}", st.manifest_current);
    let _ = writeln!(out, "  Running:      {}", st.running);
    let _ = writeln!(out, "  Healthy:      {}", st.healthy);
    if let Some(wm) = &st.active_wm {
        let _ = writeln!(out, "  Active WM:    {wm}");
    }
    if let Some(reason) = &st.health_issue {
        let _ = writeln!(out, "  Issue:        {reason}");
    }
    let _ = writeln!(out, "  Socket ready: {}", st.socket_ready);
    if let Some(sock) = &st.host_socket_path {
        let _ = writeln!(out, "  Host socket:  {}", sock.display());
    }
    let _ = writeln!(out, "  Resolution:   {}", st.resolution);
    let _ = writeln!(out, "  Backend:      {}", st.backend);
    let _ = writeln!(
        out,
        "  GPU renderer: {}",
        st.gpu_renderer.as_deref().unwrap_or("none")
    );
    let _ = writeln!(out, "  Audio ready:  {}", st.audio_ready);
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
                    if let Err(e) = cfg.save(&paths.config_file) {
                        eprintln!("Warning: autostart enabled, but failed to save config.toml: {e}");
                        return ExitCode::FAILURE;
                    }
                    println!("Enabled autostart user service.");
                    ExitCode::SUCCESS
                }
                AutostartAction::Disable => {
                    if let Err(e) = autostart::set_autostart(&sdir, &exe, false, true) {
                        eprintln!("Error: {e}");
                        return ExitCode::FAILURE;
                    }
                    cfg.autostart = false;
                    if let Err(e) = cfg.save(&paths.config_file) {
                        eprintln!("Warning: autostart disabled, but failed to save config.toml: {e}");
                        return ExitCode::FAILURE;
                    }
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
        Commands::Sandbox { action } => handle_sandbox_action(&paths, &mut cfg, action),
        Commands::Desktop { action } => handle_desktop_action(&paths, &mut cfg, action),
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

fn handle_sandbox_action(paths: &Paths, cfg: &mut Config, action: SandboxAction) -> ExitCode {
    match action {
        SandboxAction::Status => {
            println!("Operating Mode: {}", cfg.mode.as_str());
            println!("Network Mode:   {}", cfg.sandbox.network.as_str());
            println!("Read-Only Root: {}", cfg.sandbox.read_only_rootfs);
            println!(
                "Limits:         mem={}, cpus={}, pids={}",
                cfg.sandbox.memory_limit,
                cfg.sandbox
                    .cpus
                    .map(|c| format!("{c}"))
                    .unwrap_or_else(|| "unlimited".to_string()),
                cfg.sandbox.pids_limit
            );
            let report = run_checks(paths);
            for chk in report
                .checks
                .into_iter()
                .filter(|c| c.id.starts_with("sec_"))
            {
                let badge = match chk.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Warn => "WARN",
                    CheckStatus::Fail => "FAIL",
                    CheckStatus::NotApplicable => "N/A",
                };
                println!("  [{badge}] {}: {}", chk.name, chk.summary);
            }
            ExitCode::SUCCESS
        }
        SandboxAction::Proxy => {
            if !cfg.mode.is_sandbox() || cfg.sandbox.network != NetworkMode::ProxyOnly {
                eprintln!("Select sandbox network proxy first.");
                return ExitCode::FAILURE;
            }
            if let Err(e) = lifecycle::start(paths,cfg,&Default::default()) { eprintln!("{e}"); return ExitCode::FAILURE; }
            println!("Proxy active. Keep this terminal open.");
            loop { std::thread::park(); }
        }
        SandboxAction::Isolate => {
            cfg.mode = OperatingMode::Isolated;
            cfg.sandbox = security::SandboxConfig::isolated_default();
            if let Err(e) = cfg.save(&paths.config_file) { eprintln!("{e}"); return ExitCode::FAILURE; }
            println!("Saved Isolated mode. Apply with archboat start --restart-if-stale.");
            ExitCode::SUCCESS
        }
        SandboxAction::Enable => {
            if cfg.mode != OperatingMode::Hardened { cfg.sandbox = Default::default(); }
            cfg.mode = OperatingMode::Hardened;
            if let Err(e) = security::validate_sandbox_config(&cfg.sandbox) {
                eprintln!("Error: {e}");
                return ExitCode::FAILURE;
            }
            if let Err(e) = cfg.save(&paths.config_file) {
                eprintln!("Error saving config: {e}");
                return ExitCode::FAILURE;
            }
            println!(
                "Hardened Mode enabled (network={}, ro_rootfs={}, pids={}, mem={}).",
                cfg.sandbox.network.as_str(),
                cfg.sandbox.read_only_rootfs,
                cfg.sandbox.pids_limit,
                cfg.sandbox.memory_limit
            );
            println!("Run 'archboat start' (and confirm reconciliation) or 'archboat sandbox reset' to apply to the container.");
            ExitCode::SUCCESS
        }
        SandboxAction::Disable => {
            cfg.mode = OperatingMode::Normal;
            if let Err(e) = cfg.save(&paths.config_file) {
                eprintln!("Error saving config: {e}");
                return ExitCode::FAILURE;
            }
            println!("Normal Mode enabled. Run 'archboat start' (and confirm reconciliation) to apply.");
            ExitCode::SUCCESS
        }
        SandboxAction::Reset {
            purge_home,
            yes_delete_home,
            rebuild_image,
        } => {
            let mut confirmed = yes_delete_home;
            if purge_home && confirmed.is_none() && io::stdin().is_terminal() {
                confirmed = prompt_line(&format!(
                    "Type '{}' to confirm erasing /home/dev: ",
                    cfg.home_volume
                ));
            }
            let opts = CreateOptions {
                rebuild_image,
                ..Default::default()
            };
            match lifecycle::sandbox_reset(paths, cfg, purge_home, confirmed.as_deref(), &opts) {
                Ok(()) => {
                    println!(
                        "Container '{}' reset from '{}' (purge_home={purge_home}).",
                        cfg.container_name, cfg.image_name
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error resetting sandbox: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        SandboxAction::Snapshot { action } => match action {
            SnapshotAction::Create { name } => {
                match lifecycle::sandbox_snapshot_create(paths, cfg, &name, false) {
                    Ok(snap) => {
                        println!("Created snapshot '{}' ({})", snap.name, snap.tag);
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("Error creating snapshot: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            SnapshotAction::List => match lifecycle::sandbox_snapshot_list(cfg, false) {
                Ok(snaps) => {
                    if snaps.is_empty() {
                        println!("No sandbox snapshots found.");
                    } else {
                        for s in snaps {
                            println!("{}  {}  (created={})", s.name, s.tag, s.created_at_epoch);
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error listing snapshots: {e}");
                    ExitCode::FAILURE
                }
            },
            SnapshotAction::Restore { name } => {
                match lifecycle::sandbox_snapshot_restore(
                    paths,
                    cfg,
                    &name,
                    &CreateOptions::default(),
                ) {
                    Ok(()) => {
                        println!("Restored snapshot '{name}' (preserved /home/dev).");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("Error restoring snapshot: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
        },
        SandboxAction::Network { action } => {
            cfg.sandbox.network = match action {
                NetAction::Proxy => NetworkMode::ProxyOnly,
                NetAction::Enable => NetworkMode::Bridge,
                NetAction::Disable => NetworkMode::Disabled,
            };
            if let Err(e) = cfg.save(&paths.config_file) {
                eprintln!("Error saving config: {e}");
                return ExitCode::FAILURE;
            }
            println!(
                "Sandbox network set to '{}'. Run 'archboat start' to apply.",
                cfg.sandbox.network.as_str()
            );
            ExitCode::SUCCESS
        }
        SandboxAction::Limits {
            memory,
            cpus,
            pids,
            readonly,
        } => {
            let changed =
                memory.is_some() || cpus.is_some() || pids.is_some() || readonly.is_some();
            if let Some(m) = memory {
                cfg.sandbox.memory_limit = m;
            }
            if let Some(c) = cpus {
                cfg.sandbox.cpus = Some(c);
            }
            if let Some(p) = pids {
                cfg.sandbox.pids_limit = p;
            }
            if let Some(ro) = readonly {
                cfg.sandbox.read_only_rootfs = ro;
            }
            if changed {
                if let Err(e) = security::validate_sandbox_config(&cfg.sandbox) {
                    eprintln!("Error: {e}");
                    return ExitCode::FAILURE;
                }
                if let Err(e) = cfg.save(&paths.config_file) {
                    eprintln!("Error saving config: {e}");
                    return ExitCode::FAILURE;
                }
            }
            println!(
                "Sandbox limits: memory={}, cpus={}, pids_limit={}, read_only_rootfs={}",
                cfg.sandbox.memory_limit,
                cfg.sandbox
                    .cpus
                    .map(|c| format!("{c}"))
                    .unwrap_or_else(|| "unlimited".to_string()),
                cfg.sandbox.pids_limit,
                cfg.sandbox.read_only_rootfs
            );
            ExitCode::SUCCESS
        }
    }
}

fn run_desktop_operation(
    restart_if_stale: bool,
    mut operation: impl FnMut(&StartOptions) -> archboat_core::Result<()>,
) -> archboat_core::Result<()> {
    let mut opts = StartOptions { restart_if_stale, ..Default::default() };
    match operation(&opts) {
        Err(ArchBoatError::ConfirmationRequired(name, message)) if !restart_if_stale => {
            if io::stdin().is_terminal() {
                eprintln!("{message}");
                if prompt_line("Restart the container and continue? [y/N] ")
                    .is_some_and(|s| matches!(s.to_lowercase().as_str(), "y" | "yes"))
                {
                    opts.restart_if_stale = true;
                    return operation(&opts);
                }
            }
            Err(ArchBoatError::ConfirmationRequired(name, format!("{message} To approve this operation, pass --restart-if-stale.")))
        }
        result => result,
    }
}

fn handle_desktop_action(paths: &Paths, cfg: &mut Config, action: DesktopAction) -> ExitCode {
    match action {
        DesktopAction::Wm { name, packages, command, render_node } => {
            if name != "custom" && (!packages.is_empty() || !command.is_empty()) {
                eprintln!("Only a custom desktop accepts --packages and a startup command.");
                return ExitCode::FAILURE;
            }
            let mut next = cfg.clone();
            next.desktop.wm = name;
            next.desktop.render_node = render_node;
            next.desktop.custom_packages = packages;
            next.desktop.custom_command = command;
            if let Err(e) = desktop_session::check_desktop_switch(cfg, &next) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
            *cfg = next;
            if let Err(e) = cfg.save(&paths.config_file) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
            println!("Selected {}. Run archboat desktop install, then desktop start.",cfg.desktop.wm);
            ExitCode::SUCCESS
        }
        DesktopAction::Install { restart_if_stale } => match run_desktop_operation(restart_if_stale, |opts| desktop_session::install_desktop_with_options(paths, cfg, opts)) {
            Ok(()) => {
                println!(
                    "Installed desktop environment (resolution={}).",
                    cfg.desktop.resolution
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error installing desktop: {e}");
                ExitCode::FAILURE
            }
        },
        DesktopAction::Start { restart_if_stale } | DesktopAction::Restart { restart_if_stale } => {
            let restart = matches!(action, DesktopAction::Restart { .. });
            match run_desktop_operation(restart_if_stale, |opts| {
                desktop_session::start_desktop_with_options(paths, cfg, opts, restart)
            }) {
                Ok(()) => {
                    println!("Desktop session {} ({}, resolution={}).",
                        if restart { "restarted" } else { "started" }, cfg.desktop.wm, cfg.desktop.resolution);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error starting desktop: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        DesktopAction::Stop => match desktop_session::stop_desktop(cfg) {
            Ok(()) => {
                println!("Desktop session stopped.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error stopping desktop: {e}");
                ExitCode::FAILURE
            }
        },
        DesktopAction::Exec { prime, no_prime, command } => {
            let preference = (prime || no_prime).then_some(prime);
            match desktop_session::exec_desktop_app(cfg, Some(&command), preference, false) {
                Ok(code) => ExitCode::from(code as u8),
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        DesktopAction::Status => match desktop_session::desktop_status(paths, cfg) {
            Ok(st) => {
                print!("{}", format_desktop_status(&st));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error querying desktop status: {e}");
                ExitCode::FAILURE
            }
        },
        DesktopAction::Uninstall => match desktop_session::uninstall_desktop(paths, cfg) {
            Ok(()) => {
                println!("Uninstalled desktop mode.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error uninstalling desktop: {e}");
                ExitCode::FAILURE
            }
        },
        DesktopAction::Resolution { res } => match res {
            Some(r) => match desktop_session::set_desktop_resolution(paths, cfg, &r) {
                Ok(()) => {
                    println!("Desktop resolution set to '{}'.", cfg.desktop.resolution);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error setting desktop resolution: {e}");
                    ExitCode::FAILURE
                }
            },
            None => {
                println!("{}", cfg.desktop.resolution);
                ExitCode::SUCCESS
            }
        },
        DesktopAction::Open => {
            let gui_bin = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("archboat-gui")))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("archboat-gui"));
            match std::process::Command::new(&gui_bin)
                .arg("--desktop")
                .spawn()
            {
                Ok(_) => {
                    println!("Launched {} --desktop.", gui_bin.display());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Error launching '{}': {e}", gui_bin.display());
                    ExitCode::FAILURE
                }
            }
        }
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
                        let mut aur_failed = false;
                        if io::stdin().is_terminal() {
                            for pkg in &report.pending_aur {
                                let ans = prompt_line(&format!("Review AUR package '{pkg}' now? [y/N]: "));
                                if ans
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case("y") || s.eq_ignore_ascii_case("yes"))
                                    && handle_aur_install_reviewed(paths, cfg, pkg) != ExitCode::SUCCESS
                                {
                                    aur_failed = true;
                                }
                            }
                        }
                        if aur_failed {
                            return ExitCode::FAILURE;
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
    let keep_proxy = matches!(
        cli.command,
        Commands::Sandbox {
            action: SandboxAction::Proxy
        }
    );
    let warn_transient_proxy = matches!(
        cli.command,
        Commands::Create { .. } | Commands::Start { .. }
    );
    let code = run_cli(cli);
    if !keep_proxy && archboat_core::sandbox_proxy::is_owned_by_current_process() {
        if warn_transient_proxy && code == ExitCode::SUCCESS {
            eprintln!(
                "Note: ProxyOnly egress proxy was started only for this CLI command. \
                 Run 'archboat sandbox proxy' (or keep archboat-gui open) for ongoing internet access."
            );
        }
        archboat_core::sandbox_proxy::stop_if_running();
    }
    code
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

    #[test]
    fn test_cli_parses_sandbox_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["archboat", "sandbox", "enable"])
                .unwrap()
                .command,
            Commands::Sandbox {
                action: SandboxAction::Enable
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "sandbox", "snapshot", "create", "clean-1"])
                .unwrap()
                .command,
            Commands::Sandbox {
                action: SandboxAction::Snapshot {
                    action: SnapshotAction::Create { .. }
                }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "sandbox", "network", "disable"])
                .unwrap()
                .command,
            Commands::Sandbox {
                action: SandboxAction::Network {
                    action: NetAction::Disable
                }
            }
        ));
    }

    #[test]
    fn test_cli_parses_desktop_subcommands() {
        for action in ["start", "restart", "install"] {
            Cli::try_parse_from(["archboat", "desktop", action, "--restart-if-stale"]).unwrap();
        }
        Cli::try_parse_from(["archboat", "desktop", "exec", "--no-prime", "--", "glxinfo", "-B"]).unwrap();
        assert!(Cli::try_parse_from(["archboat", "desktop", "exec", "--prime", "--no-prime", "--", "glxinfo"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "install"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Install { restart_if_stale: false }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "start"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Start { restart_if_stale: false }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "stop"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Stop
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "restart"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Restart { restart_if_stale: false }
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "status"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Status
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "uninstall"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Uninstall
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "resolution"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Resolution { res: None }
            }
        ));
        match Cli::try_parse_from(["archboat", "desktop", "resolution", "1920x1080"])
            .unwrap()
            .command
        {
            Commands::Desktop {
                action: DesktopAction::Resolution { res: Some(r) },
            } => assert_eq!(r, "1920x1080"),
            other => panic!("unexpected command {other:?}"),
        }
        assert!(matches!(
            Cli::try_parse_from(["archboat", "desktop", "open"])
                .unwrap()
                .command,
            Commands::Desktop {
                action: DesktopAction::Open
            }
        ));
    }
}
