use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::security::{OperatingMode, SandboxConfig};
use crate::{ArchBoatError, Result};

/// XDG directories and file paths used by ArchBoat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
    pub packages_file: PathBuf,
    pub desktop_packages_file: PathBuf,
    pub xauth_dir: PathBuf,
    pub desktop_dir: PathBuf,
    pub icons_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub applications_dir: PathBuf,
}

impl Paths {
    /// Resolve paths from explicit config and data root directories (useful in tests).
    pub fn from_roots(config_root: &Path, data_root: &Path) -> Self {
        let config_dir = config_root.join("archboat");
        let data_dir = data_root.join("archboat");
        Self {
            config_file: config_dir.join("config.toml"),
            packages_file: config_dir.join("packages.toml"),
            desktop_packages_file: config_dir.join("desktop-packages.toml"),
            xauth_dir: data_dir.join("x"),
            desktop_dir: data_dir.join("desktop"),
            icons_dir: data_dir.join("icons"),
            logs_dir: data_dir.join("logs"),
            applications_dir: data_root.join("applications"),
            config_dir,
            data_dir,
        }
    }

    /// Resolve XDG paths from the current user's environment without writing to disk.
    pub fn from_env() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| ArchBoatError::Environment("HOME is not set".to_string()))?;

        let config_root = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));

        let data_root = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));

        Ok(Self::from_roots(&config_root, &data_root))
    }
}

/// Host directory shared into the ArchBoat container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFolder {
    pub host_path: PathBuf,
    pub container_path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

/// Canonicalized and validated shared folder mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFolder {
    pub host_path: PathBuf,
    pub container_path: PathBuf,
    pub read_only: bool,
    pub sensitive_warning: Option<String>,
}

/// Normalize user-entered memory sizes for Docker (`"20"` -> `"20g"`, `"20GB"` -> `"20g"`, `"512MB"` -> `"512m"`).
pub fn normalize_memory_limit(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "10g".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(num) = compact.strip_suffix("gb") {
        if is_positive_decimal(num) {
            return format!("{num}g");
        }
    }
    if let Some(num) = compact.strip_suffix("mb") {
        if is_positive_decimal(num) {
            return format!("{num}m");
        }
    }
    if is_positive_decimal(&compact) {
        return format!("{compact}g");
    }
    trimmed.to_string()
}

fn is_positive_decimal(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.bytes().filter(|&b| b == b'.').count() <= 1
        && s.parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0)
}

fn default_scale_percent() -> u16 {
    100
}

/// Clamp virtual desktop display scaling to a safe percentage range (`100..=250`).
pub fn normalize_display_scale(percent: u16) -> u16 {
    percent.clamp(100, 250)
}

/// Clamp GUI application scaling to a safe percentage range (`75..=250`).
pub fn normalize_app_scale(percent: u16) -> u16 {
    percent.clamp(75, 250)
}

/// Format a percentage (e.g. `125`) as a decimal scale factor (`"1.25"`, `"1.5"`, `"1"`).
pub fn format_scale_factor(percent: u16) -> String {
    if percent.is_multiple_of(100) {
        format!("{}", percent / 100)
    } else if percent.is_multiple_of(10) {
        format!("{}.{}", percent / 100, (percent % 100) / 10)
    } else {
        format!("{}.{:02}", percent / 100, percent % 100)
    }
}

/// Full desktop environment (XFCE4 + TigerVNC Xvnc) configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub wm: String,
    pub render_node: bool,
    pub custom_packages: Vec<String>,
    pub custom_command: Vec<String>,
    pub enabled: bool,
    pub resolution: String,
    #[serde(default = "default_scale_percent")]
    pub scale_percent: u16,
    pub use_prime: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            wm: "xfce4".into(),
            render_node: false,
            custom_packages: Vec::new(),
            custom_command: Vec::new(),
            enabled: false,
            resolution: "1280x800".to_string(),
            scale_percent: default_scale_percent(),
            use_prime: false,
        }
    }
}

/// Main ArchBoat configuration (`~/.config/archboat/config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub container_name: String,
    pub image_name: String,
    pub home_volume: String,
    pub memory_limit: String,
    pub shm_size: String,
    pub cpus: Option<f64>,
    pub autostart: bool,
    #[serde(default = "default_scale_percent")]
    pub app_scale_percent: u16,
    pub max_snapshots: usize,
    pub max_commit_layers: usize,
    pub shared_folders: Vec<SharedFolder>,
    pub prime_apps: BTreeMap<String, bool>,
    pub exported_apps: Vec<String>,
    pub unexported_apps: Vec<String>,
    pub mode: OperatingMode,
    pub sandbox: SandboxConfig,
    pub desktop: DesktopConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            container_name: "archboat".to_string(),
            image_name: "archboat:latest".to_string(),
            home_volume: "archboat-home".to_string(),
            memory_limit: "10g".to_string(),
            shm_size: "2g".to_string(),
            cpus: None,
            autostart: false,
            app_scale_percent: default_scale_percent(),
            max_snapshots: 1,
            max_commit_layers: 8,
            shared_folders: Vec::new(),
            prime_apps: BTreeMap::new(),
            exported_apps: Vec::new(),
            unexported_apps: Vec::new(),
            mode: OperatingMode::Normal,
            sandbox: SandboxConfig::default(),
            desktop: DesktopConfig::default(),
        }
    }
}

impl Config {
    /// Load configuration if the file exists, or return defaults without creating files.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        load_toml_or_default(path)
    }

    /// Persist configuration to disk, creating parent directories if needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        save_toml(self, path)
    }
}

/// Manifest of explicitly installed repo (`pacman`) and AUR (`aur`) packages.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PackagesManifest {
    pub pacman: Vec<String>,
    pub aur: Vec<String>,
}

impl PackagesManifest {
    /// Load package manifest if present, or return an empty manifest without creating files.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        load_toml_or_default(path)
    }

    /// Persist package manifest to disk.
    pub fn save(&self, path: &Path) -> Result<()> {
        save_toml(self, path)
    }
}

fn load_toml_or_default<T: Default + DeserializeOwned>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Ok(content) => toml::from_str(&content).map_err(|source| ArchBoatError::TomlRead {
            path: path.to_path_buf(),
            source,
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(source) => Err(ArchBoatError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn save_toml<T: Serialize>(value: &T, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ArchBoatError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = toml::to_string_pretty(value)?;
    std::fs::write(path, body).map_err(|source| ArchBoatError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn invalid_folder(path: &Path, reason: impl Into<String>) -> ArchBoatError {
    ArchBoatError::InvalidSharedFolder {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

fn validate_container_target(target: &Path) -> Result<()> {
    let raw = target.to_string_lossy();
    if raw.chars().any(|c| c.is_control()) {
        return Err(invalid_folder(target, "container path contains control characters"));
    }
    if raw.contains(':') {
        return Err(invalid_folder(
            target,
            "container path cannot contain ':' (incompatible with Docker bind syntax)",
        ));
    }
    if !target.is_absolute()
        || target
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid_folder(
            target,
            "container path must be clean and absolute with no '.' or '..'",
        ));
    }

    const FORBIDDEN_TARGETS: &[&str] = &[
        "/",
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/proc",
        "/sys",
        "/dev",
        "/tmp",
        "/home/dev",
    ];
    let private_runtime = ["/tmp/runtime", "/tmp/xauth", "/tmp/.X11-unix", "/tmp/.ICE-unix"];
    if FORBIDDEN_TARGETS.iter().any(|p| target == Path::new(p))
        || private_runtime.iter().any(|p| target.starts_with(p))
    {
        return Err(invalid_folder(
            target,
            "cannot overwrite critical container system or runtime directory",
        ));
    }
    Ok(())
}

/// Resolve symlinks on `folder.host_path` and enforce security boundaries.
pub fn validate_shared_folder(
    folder: &SharedFolder,
    home_dir: &Path,
    docker_sock: Option<&Path>,
) -> Result<ValidatedFolder> {
    validate_container_target(&folder.container_path)?;

    let canonical_host = std::fs::canonicalize(&folder.host_path).map_err(|err| {
        invalid_folder(
            &folder.host_path,
            format!("could not resolve host path (must exist): {err}"),
        )
    })?;

    if !canonical_host.is_dir() {
        return Err(invalid_folder(
            &folder.host_path,
            "shared host path must be a directory",
        ));
    }
    if canonical_host.to_string_lossy().contains(':') {
        return Err(invalid_folder(
            &folder.host_path,
            "shared host path cannot contain ':' (incompatible with Docker bind syntax)",
        ));
    }

    let canonical_home =
        std::fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());

    if canonical_host == Path::new("/") {
        return Err(invalid_folder(&folder.host_path, "cannot share host '/'"));
    }

    // Reject $HOME itself and every ancestor/parent of $HOME (e.g. /home).
    if canonical_home.starts_with(&canonical_host) {
        return Err(invalid_folder(
            &folder.host_path,
            "cannot share your home directory or any of its parent directories",
        ));
    }

    // Reject /run, /var/run, and anything beneath them.
    for runtime_root in ["/run", "/var/run"] {
        if canonical_host.starts_with(runtime_root) {
            return Err(invalid_folder(
                &folder.host_path,
                "cannot share /run or host runtime directories",
            ));
        }
    }

    // Reject explicit Docker socket path (or symlink to it) and standard Docker socket paths.
    let mut forbidden_sockets = vec![
        PathBuf::from("/run/docker.sock"),
        PathBuf::from("/var/run/docker.sock"),
    ];
    if let Some(sock) = docker_sock {
        forbidden_sockets.push(std::fs::canonicalize(sock).unwrap_or_else(|_| sock.to_path_buf()));
    }
    if let Ok(docker_host) = std::env::var("DOCKER_HOST") {
        if let Some(sock_str) = docker_host.strip_prefix("unix://") {
            let p = Path::new(sock_str);
            forbidden_sockets.push(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        }
    }
    if forbidden_sockets.iter().any(|sock| {
        canonical_host == *sock
            || canonical_host.starts_with(sock)
            || sock.starts_with(&canonical_host)
    }) {
        return Err(invalid_folder(
            &folder.host_path,
            "cannot share the Docker socket",
        ));
    }

    const FORBIDDEN_SYSTEM_ROOTS: &[&str] = &[
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/var/lib/docker",
        "/boot",
        "/root",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
    ];
    if FORBIDDEN_SYSTEM_ROOTS
        .iter()
        .any(|root| canonical_host.starts_with(root))
    {
        return Err(invalid_folder(
            &folder.host_path,
            "cannot share host system or Docker storage directories",
        ));
    }

    const SENSITIVE_REL_DIRS: &[&str] = &[
        ".ssh",
        ".gnupg",
        ".aws",
        ".kube",
        ".password-store",
        ".local/share/keyrings",
        ".config/archboat",
    ];
    let sensitive_warning = SENSITIVE_REL_DIRS.iter().find_map(|rel| {
        let sensitive = canonical_home.join(rel);
        let resolved_sensitive = std::fs::canonicalize(&sensitive).unwrap_or(sensitive);
        if canonical_host.starts_with(&resolved_sensitive)
            || resolved_sensitive.starts_with(&canonical_host)
        {
            Some(format!(
                "Warning: '{}' exposes sensitive host data ('~/{rel}') to the container",
                canonical_host.display()
            ))
        } else {
            None
        }
    });

    Ok(ValidatedFolder {
        host_path: canonical_host,
        container_path: folder.container_path.clone(),
        read_only: folder.read_only,
        sensitive_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[test]
    fn test_config_defaults_match_spec() {
        let cfg = Config::default();
        assert_eq!(cfg.container_name, "archboat");
        assert_eq!(cfg.image_name, "archboat:latest");
        assert_eq!(cfg.home_volume, "archboat-home");
        assert_eq!(cfg.memory_limit, "10g");
        assert_eq!(cfg.shm_size, "2g");
        assert_eq!(cfg.cpus, None);
        assert!(!cfg.autostart);
        assert_eq!(cfg.max_snapshots, 1);
        assert_eq!(cfg.max_commit_layers, 8);
        assert!(cfg.shared_folders.is_empty());
        assert!(!cfg.desktop.enabled);
        assert_eq!(cfg.desktop.resolution, "1280x800");
        assert_eq!(cfg.desktop.scale_percent, 100);
        assert_eq!(cfg.app_scale_percent, 100);
        assert!(!cfg.desktop.use_prime);
        assert_eq!(format_scale_factor(100), "1");
        assert_eq!(format_scale_factor(125), "1.25");
        assert_eq!(format_scale_factor(150), "1.5");
        assert_eq!(format_scale_factor(175), "1.75");
        assert_eq!(format_scale_factor(200), "2");
        assert_eq!(format_scale_factor(75), "0.75");
        assert_eq!(normalize_memory_limit("20"), "20g");
        assert_eq!(normalize_memory_limit("20 GB"), "20g");
        assert_eq!(normalize_memory_limit("512MB"), "512m");
        assert_eq!(normalize_memory_limit("10g"), "10g");
        assert_eq!(normalize_memory_limit(""), "10g");
    }

    #[test]
    fn test_config_roundtrip_toml() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("archboat/config.toml");

        let mut cfg = Config {
            memory_limit: "8g".to_string(),
            autostart: true,
            desktop: DesktopConfig {
                enabled: true,
                resolution: "1920x1080".to_string(),
                use_prime: true,
                ..Default::default()
            },
            ..Default::default()
        };
        cfg.prime_apps.insert("blender".to_string(), true);
        cfg.unexported_apps.push("qv4l2".to_string());
        cfg.shared_folders.push(SharedFolder {
            host_path: PathBuf::from("/tmp/work"),
            container_path: PathBuf::from("/home/dev/work"),
            read_only: true,
        });

        cfg.save(&path).unwrap();
        let loaded = Config::load_or_default(&path).unwrap();
        assert_eq!(cfg, loaded);
    }

    #[test]
    fn test_load_or_default_does_not_create_missing_file() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("nonexistent/config.toml");
        let cfg = Config::load_or_default(&missing).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(!missing.parent().unwrap().exists());
    }

    #[test]
    fn test_shared_folder_rejects_root_home_parents_run_and_docker_sock() {
        let tmp = tempdir().unwrap();
        let home_parent = tmp.path().join("home");
        let home_dir = home_parent.join("akash");
        let safe_sub = home_dir.join("projects");
        let run_dir = tmp.path().join("run");
        let fake_sock = run_dir.join("docker.sock");
        std::fs::create_dir_all(&safe_sub).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(&fake_sock, b"").unwrap();

        // Symlinks attempting to bypass checks.
        let link_to_home = safe_sub.join("link_home");
        let link_to_sock = safe_sub.join("link_sock");
        symlink(&home_dir, &link_to_home).unwrap();
        symlink(&fake_sock, &link_to_sock).unwrap();

        let target = PathBuf::from("/home/dev/shared");
        for forbidden in [
            PathBuf::from("/"),
            home_dir.clone(),
            home_parent.clone(),
            PathBuf::from("/run"),
            PathBuf::from("/var/run"),
            fake_sock.clone(),
            link_to_home,
            link_to_sock,
        ] {
            let folder = SharedFolder {
                host_path: forbidden.clone(),
                container_path: target.clone(),
                read_only: false,
            };
            let res = validate_shared_folder(&folder, &home_dir, Some(&fake_sock));
            assert!(
                res.is_err(),
                "expected rejection for forbidden path {forbidden:?}, got {res:?}"
            );
        }

        // Real /run/docker.sock or /run subpaths also rejected.
        let folder_run = SharedFolder {
            host_path: PathBuf::from("/run"),
            container_path: target.clone(),
            read_only: true,
        };
        assert!(validate_shared_folder(&folder_run, &home_dir, None).is_err());

        // Safe subfolder succeeds without sensitive warning.
        let ok = validate_shared_folder(
            &SharedFolder {
                host_path: safe_sub.clone(),
                container_path: target,
                read_only: false,
            },
            &home_dir,
            Some(&fake_sock),
        )
        .unwrap();
        assert_eq!(ok.host_path, std::fs::canonicalize(&safe_sub).unwrap());
        assert_eq!(ok.sensitive_warning, None);
    }

    #[test]
    fn test_shared_folder_warns_sensitive_dirs() {
        let tmp = tempdir().unwrap();
        let home_dir = tmp.path().join("akash");
        let ssh_dir = home_dir.join(".ssh");
        let gnupg_dir = home_dir.join(".gnupg");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&gnupg_dir).unwrap();

        for sensitive in [&ssh_dir, &gnupg_dir] {
            let validated = validate_shared_folder(
                &SharedFolder {
                    host_path: sensitive.clone(),
                    container_path: PathBuf::from("/home/dev/creds"),
                    read_only: true,
                },
                &home_dir,
                None,
            )
            .unwrap();
            assert!(
                validated.sensitive_warning.is_some(),
                "expected sensitive warning for {sensitive:?}"
            );
        }
    }
    #[test]
    fn shared_folders_cannot_cover_private_desktop_runtime_paths() {
        for path in ["/tmp", "/tmp/runtime/desktop", "/tmp/.X11-unix", "/tmp/.ICE-unix", "/tmp/.X11-unix/X99"] {
            assert!(validate_container_target(Path::new(path)).is_err(), "{path}");
        }
        assert!(validate_container_target(Path::new("/tmp/data")).is_ok());
    }

    #[test]
    fn test_shared_folder_rejects_docker_socket_ancestor_and_colons() {
        let tmp = tempdir().unwrap();
        let home_dir = tmp.path().join("akash");
        let docker_parent = home_dir.join(".docker");
        let docker_run = docker_parent.join("run");
        let fake_sock = docker_run.join("docker.sock");
        let colon_dir = home_dir.join("work:1");
        let safe_dir = home_dir.join("projects");
        std::fs::create_dir_all(&docker_run).unwrap();
        std::fs::write(&fake_sock, b"").unwrap();
        std::fs::create_dir_all(&colon_dir).unwrap();
        std::fs::create_dir_all(&safe_dir).unwrap();

        for ancestor in [&docker_parent, &docker_run] {
            let folder = SharedFolder {
                host_path: ancestor.clone(),
                container_path: PathBuf::from("/home/dev/shared"),
                read_only: false,
            };
            assert!(
                validate_shared_folder(&folder, &home_dir, Some(&fake_sock)).is_err(),
                "expected ancestor dir {ancestor:?} containing docker socket to be rejected"
            );
        }

        assert!(
            validate_shared_folder(
                &SharedFolder {
                    host_path: colon_dir,
                    container_path: PathBuf::from("/home/dev/work"),
                    read_only: false,
                },
                &home_dir,
                None,
            )
            .is_err(),
            "host path containing ':' must be rejected"
        );

        assert!(
            validate_shared_folder(
                &SharedFolder {
                    host_path: safe_dir,
                    container_path: PathBuf::from("/home/dev/work:1"),
                    read_only: false,
                },
                &home_dir,
                None,
            )
            .is_err(),
            "container path containing ':' must be rejected"
        );
    }
}
