use std::collections::BTreeSet;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::config::{Config, PackagesManifest, Paths};
use crate::docker::{check_free_disk_gate, docker_root_dir, DockerCli};
use crate::logs::append_log;
use crate::{ArchBoatError, Result};

/// Conservative disk headroom delta for package install/restore operations (256 MiB).
pub const EST_PACKAGE_OP_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum bytes read from a single PKGBUILD or .install file for review.
const MAX_REVIEW_FILE_BYTES: usize = 512 * 1024;

/// Result of parsing one package entry from `pacman -Ss`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacmanSearchEntry {
    pub repo: String,
    pub name: String,
    pub version: String,
    pub installed: bool,
    pub description: String,
}

/// Result of querying the AUR RPC v5 search endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AurSearchEntry {
    pub name: String,
    pub version: String,
    pub description: String,
    pub out_of_date: Option<u64>,
    pub num_votes: u64,
}

/// Result of checking AUR `.SRCINFO` dependencies against the container's package DB.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AurDepReport {
    pub satisfied_installed: Vec<String>,
    pub available_in_repos: Vec<String>,
    pub missing_aur_deps: Vec<String>,
}

/// Full AUR package preview presented for mandatory user review before `makepkg`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AurPreview {
    pub pkgname: String,
    pub pkgbuild: String,
    pub install_script: Option<String>,
    pub dep_report: AurDepReport,
}

/// Result of restoring `packages.toml` onto a freshly created/rebuilt container.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RestoreReport {
    pub restored_pacman: Vec<String>,
    pub pending_aur: Vec<String>,
}

/// Type-level approval token proving the user reviewed the `PKGBUILD` (and `.install` if any).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewedApproval {
    _private: (),
}

impl ReviewedApproval {
    /// Construct an approval token after explicit user confirmation.
    pub fn confirm_explicitly() -> Self {
        Self { _private: () }
    }
}

/// Validate a single Arch Linux package name against strict allowlist rules (`^[a-z0-9@._+-]+$`,
/// rejecting empty strings, leading `-` or `.`, `..`, `/`, whitespace, and control chars).
pub fn validate_pkg_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(ArchBoatError::InvalidPackageName {
            name: name.to_string(),
            reason: "package name cannot be empty".to_string(),
        });
    }
    if name.starts_with('-') || name.starts_with('.') {
        return Err(ArchBoatError::InvalidPackageName {
            name: name.to_string(),
            reason: "package name cannot start with '-' or '.'".to_string(),
        });
    }
    if name.contains("..") {
        return Err(ArchBoatError::InvalidPackageName {
            name: name.to_string(),
            reason: "package name cannot contain '..'".to_string(),
        });
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '@' | '.' | '_' | '+' | '-'))
    {
        return Err(ArchBoatError::InvalidPackageName {
            name: name.to_string(),
            reason: "contains disallowed characters (allowed: a-z, 0-9, @, ., _, +, -)".to_string(),
        });
    }
    Ok(())
}

/// Validate a non-empty slice of package names.
pub fn validate_pkg_names(pkgs: &[String]) -> Result<()> {
    if pkgs.is_empty() {
        return Err(ArchBoatError::InvalidPackageName {
            name: String::new(),
            reason: "at least one package name is required".to_string(),
        });
    }
    for pkg in pkgs {
        validate_pkg_name(pkg)?;
    }
    Ok(())
}

/// Build safe `pacman` install arguments inside the container.
///
/// Always uses `pacman -Syu --needed --noconfirm -- <pkgs>` to prevent partial upgrades (`-Sy <pkg>`)
/// and stale-database 404 failures.
pub fn build_pacman_install_args(pkgs: &[String]) -> Result<Vec<String>> {
    validate_pkg_names(pkgs)?;
    let mut args = vec![
        "sudo".to_string(),
        "pacman".to_string(),
        "-Syu".to_string(),
        "--needed".to_string(),
        "--noconfirm".to_string(),
        "--".to_string(),
    ];
    args.extend(pkgs.iter().cloned());
    Ok(args)
}

/// Build safe `pacman` removal arguments inside the container.
pub fn build_pacman_remove_args(pkgs: &[String]) -> Result<Vec<String>> {
    validate_pkg_names(pkgs)?;
    let mut args = vec![
        "sudo".to_string(),
        "pacman".to_string(),
        "-Rns".to_string(),
        "--noconfirm".to_string(),
        "--".to_string(),
    ];
    args.extend(pkgs.iter().cloned());
    Ok(args)
}

/// Build the pre-build sync + `makepkg -si` command sequence, gated by [`ReviewedApproval`].
pub fn build_aur_build_commands(
    _approval: &ReviewedApproval,
    pkgdir: &str,
) -> (Vec<String>, Vec<String>) {
    let sync_cmd = vec![
        "sudo".to_string(),
        "pacman".to_string(),
        "-Syu".to_string(),
        "--needed".to_string(),
        "--noconfirm".to_string(),
    ];
    let makepkg_cmd = vec![
        "env".to_string(),
        "-C".to_string(),
        pkgdir.to_string(),
        "makepkg".to_string(),
        "-si".to_string(),
        "--noconfirm".to_string(),
    ];
    (sync_cmd, makepkg_cmd)
}

/// Parse `pacman -Ss` output into structured search entries.
pub fn parse_pacman_search(output: &str) -> Vec<PacmanSearchEntry> {
    let mut entries = Vec::new();
    let mut current: Option<PacmanSearchEntry> = None;

    for raw_line in output.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }
        if !raw_line.starts_with(char::is_whitespace) {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            // Header format: `<repo>/<name> <version> [group...] [installed[: ver]]`
            let mut parts = raw_line.split_whitespace();
            let Some(repo_pkg) = parts.next() else {
                continue;
            };
            let Some((repo, name)) = repo_pkg.split_once('/') else {
                continue;
            };
            let version = parts.next().unwrap_or_default().to_string();
            let installed = raw_line.contains("[installed");
            current = Some(PacmanSearchEntry {
                repo: repo.to_string(),
                name: name.to_string(),
                version,
                installed,
                description: String::new(),
            });
        } else if let Some(entry) = current.as_mut() {
            let desc_part = raw_line.trim();
            if !desc_part.is_empty() {
                if !entry.description.is_empty() {
                    entry.description.push(' ');
                }
                entry.description.push_str(desc_part);
            }
        }
    }
    if let Some(last) = current {
        entries.push(last);
    }
    entries
}

/// Compute a sorted, deduplicated [`PackagesManifest`] from container package lists.
pub fn compute_manifest_from_lists(
    explicit_native: &[String],
    base_seed: &[String],
    explicit_foreign: &[String],
) -> PackagesManifest {
    let base: BTreeSet<&str> = base_seed
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let pacman: BTreeSet<String> = explicit_native
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !base.contains(*s))
        .map(ToString::to_string)
        .collect();

    let aur: BTreeSet<String> = explicit_foreign
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    PackagesManifest {
        pacman: pacman.into_iter().collect(),
        aur: aur.into_iter().collect(),
    }
}

/// Parse `depends` and `makedepends` (including arch-specific variants) from `.SRCINFO`.
pub fn parse_srcinfo_deps(srcinfo: &str) -> Vec<String> {
    let mut deps = BTreeSet::new();
    for line in srcinfo.lines() {
        let trimmed = line.trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if val.is_empty() {
            continue;
        }
        if key == "depends"
            || key == "makedepends"
            || key.starts_with("depends_")
            || key.starts_with("makedepends_")
        {
            deps.insert(val.to_string());
        }
    }
    deps.into_iter().collect()
}

/// Strip version comparison operators (`>=`, `<=`, `=`, `>`, `<`) for display or AUR lookup.
pub fn strip_dep_version_constraint(dep: &str) -> &str {
    dep.split(&['>', '<', '='][..]).next().unwrap_or(dep).trim()
}

/// Check AUR dependencies using a callback that simulates or runs `pacman` commands inside
/// the container (`pacman -T` for installed virtual/versioned deps, `pacman -Sp` for repo
/// virtual `provides`).
pub fn check_aur_deps_with_runner<F>(deps: &[String], mut run_pacman: F) -> Result<AurDepReport>
where
    F: FnMut(&[&str]) -> Result<(i32, String)>,
{
    let mut report = AurDepReport::default();
    if deps.is_empty() {
        return Ok(report);
    }

    let mut t_args: Vec<&str> = vec!["-T", "--"];
    for dep in deps {
        t_args.push(dep.as_str());
    }
    let (t_code, t_stdout) = run_pacman(&t_args)?;
    let unsatisfied: BTreeSet<String> = if t_code == 0 {
        BTreeSet::new()
    } else {
        t_stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect()
    };

    for dep in deps {
        if !unsatisfied.contains(dep) {
            report.satisfied_installed.push(dep.clone());
            continue;
        }
        let (sp_code, _sp_out) = run_pacman(&["-Sp", "--", dep.as_str()])?;
        if sp_code == 0 {
            report.available_in_repos.push(dep.clone());
        } else {
            report.missing_aur_deps.push(dep.clone());
        }
    }

    Ok(report)
}

fn docker_exec_capture(container: &str, cmd: &[String]) -> Result<String> {
    let mut args = vec!["exec".to_string(), container.to_string()];
    args.extend(cmd.iter().cloned());
    DockerCli::run_capture(&args)
}

fn docker_exec_status_output(container: &str, cmd: &[&str]) -> Result<(i32, String)> {
    let mut command = Command::new("docker");
    command.arg("exec").arg(container);
    command.args(cmd);
    let output = command.output().map_err(|e| ArchBoatError::PackageCommand {
        command: cmd.join(" "),
        message: e.to_string(),
    })?;
    let code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok((code, stdout))
}

/// Reject concurrent or stale-locked pacman transactions with a clear message
/// instead of letting pacman fail silently with `exited with status 1`.
pub fn ensure_pacman_unlocked(container: &str) -> Result<()> {
    let check = [
        "sh".to_string(),
        "-c".to_string(),
        "if pgrep -x pacman >/dev/null 2>&1; then echo running; elif [ -e /var/lib/pacman/db.lck ]; then echo stale; fi".to_string(),
    ];
    if let Ok(out) = docker_exec_capture(container, &check) {
        match out.trim() {
            "running" => {
                return Err(ArchBoatError::Environment(
                    "A package installation (pacman) is already running inside the container. Wait for it to finish, then try again.".to_string(),
                ));
            }
            "stale" => {
                return Err(ArchBoatError::Environment(
                    "Pacman database is locked (/var/lib/pacman/db.lck) with no active pacman process. Remove the stale lock file inside the container and retry.".to_string(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn docker_exec_inherit(container: &str, cmd: &[String]) -> Result<()> {
    if cmd.iter().any(|a| a == "pacman") {
        ensure_pacman_unlocked(container)?;
    }
    let mut args = vec!["exec".to_string(), container.to_string()];
    args.extend(cmd.iter().cloned());
    let code = DockerCli::run_inherit(&args)?;
    if code != 0 {
        return Err(ArchBoatError::PackageCommand {
            command: cmd.join(" "),
            message: format!("exited with status {code}"),
        });
    }
    Ok(())
}

/// Sync `packages.toml` from live container state (`pacman -Qqen` minus `/etc/archboat-base-pkgs`,
/// plus `pacman -Qqem`).
pub fn sync_manifest_from_container(paths: &Paths, cfg: &Config) -> Result<PackagesManifest> {
    let native_raw = docker_exec_capture(
        &cfg.container_name,
        &["pacman".to_string(), "-Qqen".to_string()],
    )?;
    // `pacman -Qqem` exits with code 1 when zero foreign packages are installed.
    let (foreign_code, foreign_raw) =
        docker_exec_status_output(&cfg.container_name, &["pacman", "-Qqem"])?;
    if foreign_code != 0 && foreign_code != 1 {
        return Err(ArchBoatError::PackageCommand {
            command: "pacman -Qqem".to_string(),
            message: format!("exited with status {foreign_code}"),
        });
    }
    let base_raw = docker_exec_capture(
        &cfg.container_name,
        &["cat".to_string(), "/etc/archboat-base-pkgs".to_string()],
    )
    .unwrap_or_default();

    let native: Vec<String> = native_raw.lines().map(ToString::to_string).collect();
    let base: Vec<String> = base_raw.lines().map(ToString::to_string).collect();
    let foreign: Vec<String> = foreign_raw.lines().map(ToString::to_string).collect();

    let manifest = compute_manifest_from_lists(&native, &base, &foreign);
    manifest.save(&paths.packages_file)?;
    Ok(manifest)
}

/// Search official Arch repositories inside the running container via `pacman -Ss`.
pub fn search_pacman(cfg: &Config, query: &str) -> Result<Vec<PacmanSearchEntry>> {
    if query.trim().is_empty() || query.chars().any(|c| c.is_control()) {
        return Err(ArchBoatError::PackageCommand {
            command: "pacman -Ss".to_string(),
            message: "search query cannot be empty or contain control characters".to_string(),
        });
    }
    let (code, stdout) =
        docker_exec_status_output(&cfg.container_name, &["pacman", "-Ss", "--", query.trim()])?;
    if code != 0 && stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(parse_pacman_search(&stdout))
}

#[derive(Debug, Deserialize)]
struct AurRpcResponse {
    #[serde(rename = "type")]
    resp_type: String,
    #[serde(default)]
    results: Vec<AurRpcResult>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AurRpcResult {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Description")]
    description: Option<String>,
    #[serde(rename = "OutOfDate")]
    out_of_date: Option<u64>,
    #[serde(rename = "NumVotes")]
    num_votes: Option<u64>,
}

fn validate_aur_search_query(query: &str) -> Result<&str> {
    let q = query.trim();
    if q.is_empty()
        || q.contains("..")
        || !q
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-'))
    {
        return Err(ArchBoatError::PackageCommand {
            command: "aur-rpc-search".to_string(),
            message: "AUR search query must be a single keyword containing only [A-Za-z0-9@._+-]"
                .to_string(),
        });
    }
    Ok(q)
}

/// Query AUR RPC v5 search endpoint.
pub fn search_aur(query: &str) -> Result<Vec<AurSearchEntry>> {
    let q = validate_aur_search_query(query)?;
    let url = format!("https://aur.archlinux.org/rpc/v5/search/{q}");
    let out = Command::new("curl")
        .args(["-g", "-fsSL", "--max-time", "20", &url])
        .output()
        .map_err(|e| ArchBoatError::PackageCommand {
            command: format!("curl {url}"),
            message: e.to_string(),
        })?;
    if !out.status.success() {
        return Err(ArchBoatError::PackageCommand {
            command: format!("curl {url}"),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    let parsed: AurRpcResponse =
        serde_json::from_slice(&out.stdout).map_err(|e| ArchBoatError::PackageCommand {
            command: "aur-rpc-parse".to_string(),
            message: e.to_string(),
        })?;
    if parsed.resp_type == "error" {
        return Err(ArchBoatError::PackageCommand {
            command: "aur-rpc".to_string(),
            message: parsed.error.unwrap_or_else(|| "unknown AUR error".to_string()),
        });
    }
    Ok(parsed
        .results
        .into_iter()
        .map(|r| AurSearchEntry {
            name: r.name,
            version: r.version,
            description: r.description.unwrap_or_default(),
            out_of_date: r.out_of_date,
            num_votes: r.num_votes.unwrap_or(0),
        })
        .collect())
}

/// Guard against mutating container packages in Hardened mode.
pub fn ensure_packages_mutable(cfg: &Config) -> Result<()> {
    if cfg.mode == crate::security::OperatingMode::Hardened {
        return Err(ArchBoatError::PackageCommand {
            command: "pacman".to_string(),
            message: "Package installation, removal, and in-place updates are blocked in Hardened mode (read-only rootfs, dropped capabilities, and no-new-privileges). Switch to Isolated or Normal mode to install packages, then snapshot or switch back to Hardened mode.".to_string(),
        });
    }
    Ok(())
}

/// Install official repository packages safely (`pacman -Syu --needed`) and sync `packages.toml`.
pub fn install_pacman(
    paths: &Paths,
    cfg: &Config,
    pkgs: &[String],
) -> Result<PackagesManifest> {
    ensure_packages_mutable(cfg)?;
    let args = build_pacman_install_args(pkgs)?;
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;
    docker_exec_inherit(&cfg.container_name, &args)?;
    let manifest = sync_manifest_from_container(paths, cfg)?;
    let archboat_bin =
        std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("archboat"));
    let mut cfg_mut = Config::load_or_default(&paths.config_file).unwrap_or_else(|_| cfg.clone());
    if cfg_mut.container_name != cfg.container_name {
        cfg_mut.container_name = cfg.container_name.clone();
    }
    if !cfg.mode.is_sandbox() {
        let _ = crate::desktop::sync_package_owned_apps(paths, &mut cfg_mut, pkgs, &archboat_bin);
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Installed pacman package(s): {}", pkgs.join(", ")),
    );
    Ok(manifest)
}

/// Remove packages (`pacman -Rns`) and sync `packages.toml`.
pub fn remove_pacman(
    paths: &Paths,
    cfg: &Config,
    pkgs: &[String],
) -> Result<PackagesManifest> {
    ensure_packages_mutable(cfg)?;
    let args = build_pacman_remove_args(pkgs)?;
    docker_exec_inherit(&cfg.container_name, &args)?;
    let manifest = sync_manifest_from_container(paths, cfg)?;
    let mut cfg_mut = Config::load_or_default(&paths.config_file).unwrap_or_else(|_| cfg.clone());
    if cfg_mut.container_name != cfg.container_name {
        cfg_mut.container_name = cfg.container_name.clone();
    }
    if !cfg.mode.is_sandbox() {
        let _ = crate::desktop::cleanup_removed_exported_apps(paths, &mut cfg_mut);
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Removed package(s): {}", pkgs.join(", ")),
    );
    Ok(manifest)
}

/// Check AUR dependencies inside the running container using `pacman -T` and `pacman -Sp`.
pub fn check_aur_deps_with_provides(container: &str, deps: &[String]) -> Result<AurDepReport> {
    check_aur_deps_with_runner(deps, |pacman_args| {
        let mut cmd = Vec::with_capacity(pacman_args.len() + 1);
        cmd.push("pacman");
        cmd.extend_from_slice(pacman_args);
        docker_exec_status_output(container, &cmd)
    })
}

fn aur_cache_dir(pkgname: &str) -> String {
    format!("/home/dev/.cache/archboat/aur/{pkgname}")
}

/// Clone/update an AUR package repo inside `/home/dev/.cache/archboat/aur/<pkgname>` and load its
/// `PKGBUILD`, `.install` (if present), and virtual-`provides`-aware dependency report.
pub fn fetch_aur_preview(cfg: &Config, pkgname: &str) -> Result<AurPreview> {
    ensure_packages_mutable(cfg)?;
    validate_pkg_name(pkgname)?;
    let pkgdir = aur_cache_dir(pkgname);
    let repo_url = format!("https://aur.archlinux.org/{pkgname}.git");

    docker_exec_capture(
        &cfg.container_name,
        &[
            "mkdir".to_string(),
            "-p".to_string(),
            "/home/dev/.cache/archboat/aur".to_string(),
        ],
    )?;

    let (exists_code, _) =
        docker_exec_status_output(&cfg.container_name, &["test", "-d", &format!("{pkgdir}/.git")])?;
    if exists_code == 0 {
        docker_exec_capture(
            &cfg.container_name,
            &[
                "git".to_string(),
                "-C".to_string(),
                pkgdir.clone(),
                "fetch".to_string(),
                "--depth=1".to_string(),
                "origin".to_string(),
            ],
        )?;
        docker_exec_capture(
            &cfg.container_name,
            &[
                "git".to_string(),
                "-C".to_string(),
                pkgdir.clone(),
                "reset".to_string(),
                "--hard".to_string(),
                "FETCH_HEAD".to_string(),
            ],
        )?;
    } else {
        let _ = docker_exec_capture(
            &cfg.container_name,
            &["rm".to_string(), "-rf".to_string(), pkgdir.clone()],
        );
        docker_exec_capture(
            &cfg.container_name,
            &[
                "git".to_string(),
                "clone".to_string(),
                "--depth=1".to_string(),
                repo_url,
                pkgdir.clone(),
            ],
        )?;
    }

    let pkgbuild = validate_review_file(
        "PKGBUILD",
        docker_exec_capture(
            &cfg.container_name,
            &["cat".to_string(), format!("{pkgdir}/PKGBUILD")],
        )?,
    )?;

    let srcinfo = match docker_exec_capture(
        &cfg.container_name,
        &["cat".to_string(), format!("{pkgdir}/.SRCINFO")],
    ) {
        Ok(s) if !s.trim().is_empty() => s,
        _ => docker_exec_capture(
            &cfg.container_name,
            &[
                "env".to_string(),
                "-C".to_string(),
                pkgdir.clone(),
                "makepkg".to_string(),
                "--printsrcinfo".to_string(),
            ],
        )?,
    };

    let deps = parse_srcinfo_deps(&srcinfo);
    let dep_report = check_aur_deps_with_provides(&cfg.container_name, &deps)?;

    // Check for `.install` file declared in .SRCINFO (expanded), PKGBUILD, or `<pkgname>.install`.
    let install_name = resolve_install_filename(&srcinfo, &pkgbuild, pkgname);
    let install_path = format!("{pkgdir}/{install_name}");
    let install_script =
        match docker_exec_status_output(&cfg.container_name, &["test", "-f", &install_path]) {
            Ok((0, _)) => {
                let content =
                    docker_exec_capture(&cfg.container_name, &["cat".to_string(), install_path])?;
                Some(validate_review_file(&install_name, content)?)
            }
            _ => None,
        };

    Ok(AurPreview {
        pkgname: pkgname.to_string(),
        pkgbuild,
        install_script,
        dep_report,
    })
}

fn validate_review_file(label: &str, content: String) -> Result<String> {
    if content.len() > MAX_REVIEW_FILE_BYTES {
        return Err(ArchBoatError::PackageCommand {
            command: "fetch_aur_preview".to_string(),
            message: format!(
                "{label} exceeds {} bytes review limit ({} bytes); inspect manually instead of truncating",
                MAX_REVIEW_FILE_BYTES,
                content.len()
            ),
        });
    }
    Ok(content)
}

fn sanitize_install_candidate(raw: &str) -> Option<String> {
    let clean = raw.trim().trim_matches(|c| c == '\'' || c == '"');
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains("..")
        || clean.contains('$')
        || clean.chars().any(char::is_control)
    {
        return None;
    }
    Some(clean.to_string())
}

fn parse_srcinfo_install_filename(srcinfo: &str) -> Option<String> {
    for line in srcinfo.lines() {
        let Some((key, val)) = line.trim().split_once('=') else {
            continue;
        };
        if key.trim() == "install" {
            if let Some(name) = sanitize_install_candidate(val) {
                return Some(name);
            }
        }
    }
    None
}

fn parse_install_filename(pkgbuild: &str, pkgname: &str) -> Option<String> {
    for line in pkgbuild.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("install=") {
            let clean = rest
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(|c| c == '\'' || c == '"')
                .replace("${pkgname}", pkgname)
                .replace("$pkgname", pkgname);
            if let Some(valid) = sanitize_install_candidate(&clean) {
                return Some(valid);
            }
        }
    }
    None
}

fn resolve_install_filename(srcinfo: &str, pkgbuild: &str, pkgname: &str) -> String {
    parse_srcinfo_install_filename(srcinfo)
        .or_else(|| parse_install_filename(pkgbuild, pkgname))
        .unwrap_or_else(|| format!("{pkgname}.install"))
}

fn verify_reviewed_aur_files(
    preview: &AurPreview,
    current_pkgbuild: &str,
    current_install: Option<&str>,
) -> Result<()> {
    if current_pkgbuild != preview.pkgbuild {
        return Err(ArchBoatError::PackageCommand {
            command: format!("aur {}", preview.pkgname),
            message: "Cached PKGBUILD changed since review; re-preview before building".to_string(),
        });
    }
    if current_install != preview.install_script.as_deref() {
        return Err(ArchBoatError::PackageCommand {
            command: format!("aur {}", preview.pkgname),
            message: "Cached .install script changed since review; re-preview before building"
                .to_string(),
        });
    }
    Ok(())
}

/// Build and install an explicitly reviewed AUR package (`makepkg -si`), after verifying no
/// missing AUR-only dependencies remain (`4A`), checking the cached files still match the
/// reviewed preview, and refreshing/upgrading official repos (`-Syu`).
pub fn build_reviewed_aur(
    paths: &Paths,
    cfg: &Config,
    preview: &AurPreview,
    approval: &ReviewedApproval,
) -> Result<PackagesManifest> {
    ensure_packages_mutable(cfg)?;
    validate_pkg_name(&preview.pkgname)?;
    if !preview.dep_report.missing_aur_deps.is_empty() {
        return Err(ArchBoatError::PackageCommand {
            command: format!("aur {}", preview.pkgname),
            message: format!(
                "Missing AUR-only dependencies (review and install these first): {}",
                preview.dep_report.missing_aur_deps.join(", ")
            ),
        });
    }
    check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;

    let pkgdir = aur_cache_dir(&preview.pkgname);
    let current_pkgbuild = validate_review_file(
        "PKGBUILD",
        docker_exec_capture(
            &cfg.container_name,
            &["cat".to_string(), format!("{pkgdir}/PKGBUILD")],
        )?,
    )?;
    let current_srcinfo = docker_exec_capture(
        &cfg.container_name,
        &["cat".to_string(), format!("{pkgdir}/.SRCINFO")],
    )
    .unwrap_or_default();
    let install_name = resolve_install_filename(&current_srcinfo, &current_pkgbuild, &preview.pkgname);
    let install_path = format!("{pkgdir}/{install_name}");
    let current_install =
        match docker_exec_status_output(&cfg.container_name, &["test", "-f", &install_path]) {
            Ok((0, _)) => Some(validate_review_file(
                &install_name,
                docker_exec_capture(&cfg.container_name, &["cat".to_string(), install_path])?,
            )?),
            _ => None,
        };
    verify_reviewed_aur_files(preview, &current_pkgbuild, current_install.as_deref())?;

    let (sync_cmd, makepkg_cmd) = build_aur_build_commands(approval, &pkgdir);
    docker_exec_inherit(&cfg.container_name, &sync_cmd)?;
    docker_exec_inherit(&cfg.container_name, &makepkg_cmd)?;

    let manifest = sync_manifest_from_container(paths, cfg)?;
    let archboat_bin =
        std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("archboat"));
    let mut cfg_mut = Config::load_or_default(&paths.config_file).unwrap_or_else(|_| cfg.clone());
    if cfg_mut.container_name != cfg.container_name {
        cfg_mut.container_name = cfg.container_name.clone();
    }
    if !cfg.mode.is_sandbox() {
    let _ = crate::desktop::sync_package_owned_apps(
        paths,
        &mut cfg_mut,
        std::slice::from_ref(&preview.pkgname),
        &archboat_bin,
    );
    }
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Built and installed reviewed AUR package '{}'", preview.pkgname),
    );
    Ok(manifest)
}

/// Restore `pacman` packages from `packages.toml` automatically (`2A`), returning any `aur`
/// packages that remain pending explicit `PKGBUILD` review.
pub fn restore_pacman(paths: &Paths, cfg: &Config) -> Result<RestoreReport> {
    ensure_packages_mutable(cfg)?;
    let manifest = PackagesManifest::load_or_default(&paths.packages_file)?;
    if !manifest.pacman.is_empty() {
        check_free_disk_gate(&docker_root_dir(), EST_PACKAGE_OP_BYTES)?;
        let args = build_pacman_install_args(&manifest.pacman)?;
        docker_exec_inherit(&cfg.container_name, &args)?;
        let _ = append_log(
            &paths.logs_dir,
            "INFO",
            &format!(
                "Restored {} pacman package(s) from packages.toml",
                manifest.pacman.len()
            ),
        );
    }
    Ok(RestoreReport {
        restored_pacman: manifest.pacman,
        pending_aur: manifest.aur,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_pkg_name_rejects_shell_and_flags() {
        assert!(validate_pkg_name("lib32-mesa").is_ok());
        assert!(validate_pkg_name("ttf-fira-code").is_ok());
        assert!(validate_pkg_name("zen-browser-bin").is_ok());
        assert!(validate_pkg_name("gcc+").is_ok());
        assert!(validate_pkg_name("foo@1.2_3").is_ok());

        for bad in [
            "",
            "-rf",
            ".hidden",
            "../bar",
            "foo/bar",
            "foo;rm",
            "foo bar",
            "FooBar",
            "pkg$(id)",
            "pkg\nrm",
        ] {
            assert!(validate_pkg_name(bad).is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn test_parse_pacman_search_extracts_repo_name_ver_installed() {
        let sample = "\
extra/firefox 133.0-1 [installed]
    Fast, Private & Safe Web Browser
extra/feh 3.10.3-1 (1.2 MiB 3.4 MiB)
    Fast and light imlib2 image viewer
multilib/lib32-mesa 24.3.1-1 [installed: 24.2.0-1]
    Open-source OpenGL drivers (32-bit)
";
        let entries = parse_pacman_search(sample);
        assert_eq!(entries.len(), 3);

        assert_eq!(entries[0].repo, "extra");
        assert_eq!(entries[0].name, "firefox");
        assert_eq!(entries[0].version, "133.0-1");
        assert!(entries[0].installed);
        assert_eq!(entries[0].description, "Fast, Private & Safe Web Browser");

        assert_eq!(entries[1].repo, "extra");
        assert_eq!(entries[1].name, "feh");
        assert!(!entries[1].installed);

        assert_eq!(entries[2].repo, "multilib");
        assert_eq!(entries[2].name, "lib32-mesa");
        assert!(entries[2].installed);
    }

    #[test]
    fn test_sync_manifest_from_container_excludes_base_seed_keeps_manual_native_and_foreign() {
        let base_seed = vec![
            "base-devel".to_string(),
            "git".to_string(),
            "mesa".to_string(),
            "sudo".to_string(),
        ];
        let explicit_native = vec![
            "git".to_string(),
            "feh".to_string(),
            "mesa".to_string(),
            "xournalpp".to_string(),
        ];
        let explicit_foreign = vec!["yay-bin".to_string(), "zen-browser-bin".to_string()];

        let manifest = compute_manifest_from_lists(&explicit_native, &base_seed, &explicit_foreign);
        assert_eq!(manifest.pacman, vec!["feh", "xournalpp"]);
        assert_eq!(manifest.aur, vec!["yay-bin", "zen-browser-bin"]);
    }

    #[test]
    fn test_pacman_install_never_emits_partial_upgrade_sy() {
        let args = build_pacman_install_args(&["feh".to_string(), "xournalpp".to_string()]).unwrap();
        assert_eq!(
            args,
            vec!["sudo", "pacman", "-Syu", "--needed", "--noconfirm", "--", "feh", "xournalpp"]
        );
        assert!(!args.iter().any(|a| a == "-Sy" || a == "-S"));
        assert!(args.iter().any(|a| a == "-Syu"));
    }

    #[test]
    fn test_aur_dep_checker_handles_virtual_provides_and_version_bounds() {
        let deps = vec![
            "libpulse".to_string(),
            "java-runtime>=17".to_string(),
            "sh".to_string(),
            "aur-helper-dep>=1.0".to_string(),
        ];
        let report = check_aur_deps_with_runner(&deps, |args| {
            if args[0] == "-T" {
                // Assume `libpulse` and `sh` are already installed; `java-runtime>=17` and
                // `aur-helper-dep>=1.0` are not yet installed.
                return Ok((127, "java-runtime>=17\naur-helper-dep>=1.0\n".to_string()));
            }
            if args[0] == "-Sp" {
                // `java-runtime>=17` is satisfied by official repo virtual `provides` (e.g. jre-openjdk).
                if args[2] == "java-runtime>=17" {
                    return Ok((0, "https://mirror/jre-openjdk.pkg.tar.zst\n".to_string()));
                }
                return Ok((1, String::new()));
            }
            unreachable!("unexpected pacman args: {args:?}");
        })
        .unwrap();

        assert_eq!(report.satisfied_installed, vec!["libpulse", "sh"]);
        assert_eq!(report.available_in_repos, vec!["java-runtime>=17"]);
        assert_eq!(report.missing_aur_deps, vec!["aur-helper-dep>=1.0"]);
    }

    #[test]
    fn test_makepkg_requires_reviewed_approval_and_uses_safe_sync() {
        let approval = ReviewedApproval::confirm_explicitly();
        let (sync_cmd, makepkg_cmd) =
            build_aur_build_commands(&approval, "/home/dev/.cache/archboat/aur/foo");
        assert_eq!(
            sync_cmd,
            vec!["sudo", "pacman", "-Syu", "--needed", "--noconfirm"]
        );
        assert!(!sync_cmd.iter().any(|a| a == "-Sy"));
        assert_eq!(
            makepkg_cmd,
            vec![
                "env",
                "-C",
                "/home/dev/.cache/archboat/aur/foo",
                "makepkg",
                "-si",
                "--noconfirm"
            ]
        );
    }

    #[test]
    fn test_hardened_mode_blocks_package_mutations() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::from_roots(tmp.path(), tmp.path());
        let cfg = Config {
            mode: crate::security::OperatingMode::Hardened,
            ..Default::default()
        };
        let pkgs = vec!["htop".to_string()];

        assert!(ensure_packages_mutable(&cfg).is_err());
        assert!(install_pacman(&paths, &cfg, &pkgs).is_err());
        assert!(remove_pacman(&paths, &cfg, &pkgs).is_err());
        assert!(fetch_aur_preview(&cfg, "yay-bin").is_err());

        let preview = AurPreview {
            pkgname: "yay-bin".to_string(),
            pkgbuild: "pkgname=yay-bin".to_string(),
            install_script: None,
            dep_report: AurDepReport::default(),
        };
        let approval = ReviewedApproval::confirm_explicitly();
        assert!(build_reviewed_aur(&paths, &cfg, &preview, &approval).is_err());

        let normal_cfg = Config::default();
        assert!(ensure_packages_mutable(&normal_cfg).is_ok());
    }

    #[test]
    fn test_aur_install_script_expansion_oversized_rejection_and_search_validation() {
        assert_eq!(
            parse_install_filename("pkgname=foo\ninstall=$pkgname.install\n", "foo").as_deref(),
            Some("foo.install")
        );
        assert_eq!(
            parse_install_filename("pkgname=bar\ninstall=\"${pkgname}.install\"\n", "bar").as_deref(),
            Some("bar.install")
        );
        assert_eq!(
            resolve_install_filename(
                "pkgbase = baz\n\tinstall = custom.install\n",
                "pkgname=baz\ninstall=$_other.install\n",
                "baz"
            ),
            "custom.install"
        );
        assert_eq!(
            resolve_install_filename("", "pkgname=evil\ninstall=../evil.install\n", "evil"),
            "evil.install"
        );

        // Multi-byte UTF-8 crossing the 512 KiB boundary must reject cleanly without panicking.
        let oversized = "🦀".repeat(MAX_REVIEW_FILE_BYTES / 4 + 10);
        assert!(validate_review_file("foo.install", oversized).is_err());

        let preview = AurPreview {
            pkgname: "foo".into(),
            pkgbuild: "pkgname=foo\n".into(),
            install_script: Some("post_install() { :; }\n".into()),
            dep_report: AurDepReport::default(),
        };
        assert!(verify_reviewed_aur_files(&preview, "pkgname=foo\n", Some("post_install() { :; }\n")).is_ok());
        assert!(verify_reviewed_aur_files(&preview, "pkgname=foo\n# tampered\n", Some("post_install() { :; }\n")).is_err());
        assert!(verify_reviewed_aur_files(&preview, "pkgname=foo\n", Some("evil")).is_err());

        assert!(validate_aur_search_query("yay-bin").is_ok());
        assert!(search_aur("../info?arg[]=foo").is_err());
        assert!(search_aur("foo[1-9]").is_err());
        assert!(search_aur("foo#bar").is_err());
    }
}
