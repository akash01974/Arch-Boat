use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::{ArchBoatError, Result};

/// Operating mode for the ArchBoat container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatingMode {
    #[default]
    Normal,
    /// Writable isolated sandbox: zero host folders mounted, strict resource/seccomp/AppArmor
    /// caps, and full package/WM installability inside the container's own overlay & volume.
    Isolated,
    /// Maximum read-only lockdown (`--read-only`, `--cap-drop ALL`, `no-new-privileges`).
    Hardened,
}

impl OperatingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            OperatingMode::Normal => "normal",
            OperatingMode::Isolated => "isolated",
            OperatingMode::Hardened => "hardened",
        }
    }

    /// Returns true for modes that isolate the host filesystem and apply sandbox limits.
    pub fn is_sandbox(self) -> bool {
        matches!(self, OperatingMode::Isolated | OperatingMode::Hardened)
    }
}

/// Network mode for the ArchBoat container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    #[default]
    Bridge,
    /// Kernel `--network none` with a host Unix-socket HTTP/HTTPS proxy that blocks localhost & LAN.
    ProxyOnly,
    Disabled,
}

impl NetworkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkMode::Bridge => "bridge",
            NetworkMode::ProxyOnly => "proxy_only",
            NetworkMode::Disabled => "none",
        }
    }
}

/// Centralized configuration for Hardened Rough-Use Mode (`[sandbox]` in `config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxConfig {
    pub network: NetworkMode,
    pub read_only_rootfs: bool,
    pub pids_limit: u32,
    pub memory_limit: String,
    pub cpus: Option<f64>,
    pub storage_limit: Option<String>,
    pub drop_all_caps: bool,
    pub add_caps: Vec<String>,
    pub no_new_privileges: bool,
    pub seccomp_profile: String,
    pub apparmor_profile: Option<String>,
    pub allow_wayland: bool,
    pub allow_x11: bool,
    pub allow_audio: bool,
    pub allow_gpu: bool,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            network: NetworkMode::Disabled,
            read_only_rootfs: true,
            pids_limit: 256,
            memory_limit: "4g".to_string(),
            cpus: Some(2.0),
            storage_limit: None,
            drop_all_caps: true,
            add_caps: Vec::new(),
            no_new_privileges: true,
            seccomp_profile: "builtin".to_string(),
            apparmor_profile: Some("docker-default".to_string()),
            allow_wayland: true,
            allow_x11: true,
            allow_audio: true,
            allow_gpu: true,
        }
    }
}

impl SandboxConfig {
    /// Recommended sandbox preset for [`OperatingMode::Isolated`]: zero host Wayland/X11
    /// passthrough by default, internet-only egress proxy, and writable overlay for installing
    /// packages and window managers without touching the host.
    pub fn isolated_default() -> Self {
        Self {
            network: NetworkMode::ProxyOnly,
            read_only_rootfs: false,
            pids_limit: 512,
            memory_limit: "6g".to_string(),
            cpus: Some(4.0),
            storage_limit: None,
            drop_all_caps: false,
            add_caps: Vec::new(),
            no_new_privileges: false,
            seccomp_profile: "builtin".to_string(),
            apparmor_profile: Some("docker-default".to_string()),
            allow_wayland: false,
            allow_x11: false,
            allow_audio: false,
            allow_gpu: false,
        }
    }
}

/// Host Docker security & storage capabilities detected read-only from `docker info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HostSecuritySupport {
    pub seccomp_builtin: bool,
    pub apparmor_available: bool,
    pub storage_opt_supported: bool,
}

/// Parse `docker info --format '{{.Driver}}|{{.SecurityOptions}}'` output.
pub fn parse_host_security_support(driver: &str, security_options: &str) -> HostSecuritySupport {
    let lower_opts = security_options.to_ascii_lowercase();
    let lower_driver = driver.trim().to_ascii_lowercase();
    HostSecuritySupport {
        seccomp_builtin: lower_opts.contains("seccomp"),
        apparmor_available: lower_opts.contains("apparmor"),
        // Docker overlay2/overlayfs only supports `--storage-opt size=` on xfs with pquota.
        storage_opt_supported: matches!(lower_driver.as_str(), "devicemapper" | "btrfs"),
    }
}

/// Probe host Docker security support via `docker info` (read-only).
pub fn probe_host_security_support() -> HostSecuritySupport {
    let Ok(out) = Command::new("docker")
        .args(["info", "--format", "{{.Driver}}|{{.SecurityOptions}}"])
        .output()
    else {
        return HostSecuritySupport::default();
    };
    if !out.status.success() {
        return HostSecuritySupport::default();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (driver, opts) = text.trim().split_once('|').unwrap_or(("", ""));
    parse_host_security_support(driver, opts)
}

/// Validate a snapshot name (`^[a-z0-9][a-z0-9._-]{0,47}$`).
pub fn validate_snapshot_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 48 {
        return Err(ArchBoatError::Environment(
            "snapshot name must be 1..=48 characters".to_string(),
        ));
    }
    if name.contains("..") {
        return Err(ArchBoatError::Environment(
            "snapshot name cannot contain '..'".to_string(),
        ));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(ArchBoatError::Environment(
            "snapshot name cannot be empty".to_string(),
        ));
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(ArchBoatError::Environment(format!(
            "snapshot name '{name}' must start with [a-z0-9]"
        )));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ArchBoatError::Environment(format!(
            "snapshot name '{name}' may only contain [a-z0-9._-]"
        )));
    }
    Ok(())
}

/// Validate a Linux capability name (e.g. `NET_BIND_SERVICE`).
pub fn validate_capability_name(cap: &str) -> Result<()> {
    if cap.is_empty()
        || cap.len() > 32
        || !cap
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(ArchBoatError::Environment(format!(
            "invalid Linux capability '{cap}' (expected uppercase [A-Z0-9_]+)"
        )));
    }
    Ok(())
}

/// Validate a [`SandboxConfig`] before persisting or applying it to `docker run`.
pub fn validate_sandbox_config(sandbox: &SandboxConfig) -> Result<()> {
    if !(32..=65536).contains(&sandbox.pids_limit) {
        return Err(ArchBoatError::Environment(format!(
            "pids_limit {} out of safe range (32..=65536)",
            sandbox.pids_limit
        )));
    }
    if let Some(cpus) = sandbox.cpus {
        if !cpus.is_finite() || cpus <= 0.0 || cpus > 64.0 {
            return Err(ArchBoatError::Environment(format!(
                "cpus {cpus} out of range (0.0 < cpus <= 64.0)"
            )));
        }
    }
    if sandbox.memory_limit.trim().is_empty()
        || sandbox
            .memory_limit
            .chars()
            .any(|c| !c.is_ascii_alphanumeric() && c != '.')
    {
        return Err(ArchBoatError::Environment(format!(
            "invalid sandbox memory_limit '{}'",
            sandbox.memory_limit
        )));
    }
    if let Some(storage) = &sandbox.storage_limit {
        if storage.trim().is_empty()
            || storage
                .chars()
                .any(|c| !c.is_ascii_alphanumeric() && c != '.')
        {
            return Err(ArchBoatError::Environment(format!(
                "invalid sandbox storage_limit '{storage}'"
            )));
        }
    }
    if sandbox.seccomp_profile.trim().is_empty()
        || sandbox.seccomp_profile.chars().any(char::is_control)
    {
        return Err(ArchBoatError::Environment(
            "invalid seccomp_profile".to_string(),
        ));
    }
    if let Some(aa) = &sandbox.apparmor_profile {
        if aa.trim().is_empty() || aa.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ArchBoatError::Environment(
                "invalid apparmor_profile".to_string(),
            ));
        }
    }
    for cap in &sandbox.add_caps {
        validate_capability_name(cap)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_sandbox_config_defaults_and_bounds() {
        let valid = SandboxConfig::default();
        assert!(validate_sandbox_config(&valid).is_ok());

        let mut bad_pids = valid.clone();
        bad_pids.pids_limit = 4;
        assert!(validate_sandbox_config(&bad_pids).is_err());

        let mut bad_cap = valid.clone();
        bad_cap.add_caps.push("cap_sys_admin;rm".to_string());
        assert!(validate_sandbox_config(&bad_cap).is_err());

        let mut bad_mem = valid;
        bad_mem.memory_limit = "4g --privileged".to_string();
        assert!(validate_sandbox_config(&bad_mem).is_err());
    }

    #[test]
    fn test_validate_snapshot_name() {
        assert!(validate_snapshot_name("clean-state-1").is_ok());
        assert!(validate_snapshot_name("pre_aur.test").is_ok());
        for bad in ["", "../evil", "-dash", ".dot", "Upper", "with space", "a;b"] {
            assert!(validate_snapshot_name(bad).is_err(), "expected '{bad}' to fail");
        }
    }

    #[test]
    fn test_parse_host_security_support() {
        let s = parse_host_security_support(
            "overlayfs",
            "[name=seccomp,profile=builtin name=cgroupns]",
        );
        assert!(s.seccomp_builtin);
        assert!(!s.apparmor_available);
        assert!(!s.storage_opt_supported);

        let aa = parse_host_security_support(
            "btrfs",
            "[name=apparmor name=seccomp,profile=builtin]",
        );
        assert!(aa.seccomp_builtin);
        assert!(aa.apparmor_available);
        assert!(aa.storage_opt_supported);
    }
}
