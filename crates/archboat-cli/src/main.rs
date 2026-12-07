use std::process::ExitCode;

use archboat_core::config::Paths;
use archboat_core::doctor::{run_checks, CheckStatus, DoctorReport};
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

fn doctor_exit_code(report: &DoctorReport) -> ExitCode {
    if report.has_failures {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Commands::Doctor { json } => {
            let paths = match Paths::from_env() {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("Error resolving paths: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let report = run_checks(&paths);
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("Failed to serialize JSON report: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print!("{}", format_doctor_report(&report));
            }
            doctor_exit_code(&report)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archboat_core::doctor::{CheckResult, SECURITY_NOTICE};

    #[test]
    fn test_cli_parses_doctor_json_flag() {
        let cli = Cli::try_parse_from(["archboat", "doctor", "--json"]).unwrap();
        assert!(matches!(cli.command, Commands::Doctor { json: true }));

        let cli_plain = Cli::try_parse_from(["archboat", "doctor"]).unwrap();
        assert!(matches!(cli_plain.command, Commands::Doctor { json: false }));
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
