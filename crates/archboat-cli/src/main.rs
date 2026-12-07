use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use archboat_core::autostart;
use archboat_core::config::{Config, Paths};
use archboat_core::doctor::{run_checks, CheckStatus, DoctorReport};
use archboat_core::lifecycle::{
    self, CreateOptions, LifecycleStatus, StartOptions, UpdateOptions,
};
use archboat_core::logs::read_recent_logs;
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
}
