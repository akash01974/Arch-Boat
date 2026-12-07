use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::docker::{docker_root_dir, list_managed_snapshots, DockerCli};
use crate::{ArchBoatError, Result};

/// Live CPU, memory, and network usage parsed from `docker stats --no-stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerMetrics {
    pub cpu_percent: f64,
    pub mem_used_bytes: u64,
    pub mem_limit_bytes: u64,
    pub net_rx: String,
    pub net_tx: String,
}

/// Host filesystem and ArchBoat Docker storage metrics.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiskMetrics {
    pub host_free_bytes: u64,
    pub host_total_bytes: u64,
    pub docker_image_bytes: u64,
    pub home_volume_bytes: u64,
    pub snapshot_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct RawDockerStats {
    #[serde(rename = "CPUPerc")]
    cpu_perc: String,
    #[serde(rename = "MemUsage")]
    mem_usage: String,
    #[serde(rename = "NetIO")]
    net_io: String,
}

/// Parse a Docker human-readable byte string (e.g. `"412.5MiB"`, `"10GiB"`, `"1.2kB"`).
pub fn parse_human_bytes(raw: &str) -> Result<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(ArchBoatError::Environment("empty byte size".to_string()));
    }
    let split_idx = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num_str, unit) = s.split_at(split_idx);
    let value: f64 = num_str.trim().parse().map_err(|_| {
        ArchBoatError::Environment(format!("invalid numeric byte size '{raw}'"))
    })?;
    let mult: f64 = match unit.trim() {
        "" | "B" | "b" => 1.0,
        "KiB" | "kiB" => 1024.0,
        "MiB" | "miB" => 1024.0 * 1024.0,
        "GiB" | "giB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" | "tiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" | "KB" => 1000.0,
        "MB" | "mB" => 1000.0 * 1000.0,
        "GB" | "gB" => 1000.0 * 1000.0 * 1000.0,
        "TB" | "tB" => 1000.0 * 1000.0 * 1000.0 * 1000.0,
        other => {
            return Err(ArchBoatError::Environment(format!(
                "unknown byte unit '{other}' in '{raw}'"
            )))
        }
    };
    Ok((value * mult).round() as u64)
}

/// Parse one JSON line from `docker stats --no-stream --format '{{json .}}'`.
pub fn parse_docker_stats_json(json_line: &str) -> Result<ContainerMetrics> {
    let raw: RawDockerStats = serde_json::from_str(json_line.trim()).map_err(|e| {
        ArchBoatError::Environment(format!("failed to parse docker stats JSON: {e}"))
    })?;

    let cpu_str = raw.cpu_perc.trim().trim_end_matches('%').trim();
    let cpu_percent: f64 = cpu_str.parse().map_err(|_| {
        ArchBoatError::Environment(format!("invalid CPU percentage '{}'", raw.cpu_perc))
    })?;

    let (used_part, limit_part) = raw.mem_usage.split_once('/').ok_or_else(|| {
        ArchBoatError::Environment(format!("invalid MemUsage '{}'", raw.mem_usage))
    })?;
    let mem_used_bytes = parse_human_bytes(used_part)?;
    let mem_limit_bytes = parse_human_bytes(limit_part)?;

    let (net_rx, net_tx) = raw
        .net_io
        .split_once('/')
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .unwrap_or_else(|| ("0B".to_string(), "0B".to_string()));

    Ok(ContainerMetrics {
        cpu_percent,
        mem_used_bytes,
        mem_limit_bytes,
        net_rx,
        net_tx,
    })
}

/// Query live stats for a running container; returns `Ok(None)` if not running.
pub fn collect_container_metrics(container: &str) -> Result<Option<ContainerMetrics>> {
    let out = Command::new("docker")
        .args(["stats", "--no-stream", "--format", "{{json .}}", container])
        .output()
        .map_err(|e| ArchBoatError::DockerCommand {
            command: "docker stats".to_string(),
            message: e.to_string(),
        })?;
    if !out.status.success() {
        return Ok(None);
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    parse_docker_stats_json(trimmed).map(Some)
}

fn statvfs_bytes(path: &Path) -> (u64, u64) {
    let probe = if path.exists() { path } else { Path::new("/") };
    let Ok(cstr) = CString::new(probe.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cstr.as_ptr(), &mut vfs) };
    if rc != 0 {
        return (0, 0);
    }
    let frsize = vfs.f_frsize as u64;
    let free = (vfs.f_bavail as u64).saturating_mul(frsize);
    let total = (vfs.f_blocks as u64).saturating_mul(frsize);
    (free, total)
}

fn query_image_size_bytes(image_ref: &str) -> u64 {
    DockerCli::run_capture(&[
        "image".to_string(),
        "inspect".to_string(),
        "--format".to_string(),
        "{{.Size}}".to_string(),
        image_ref.to_string(),
    ])
    .ok()
    .and_then(|s| s.trim().parse::<u64>().ok())
    .unwrap_or(0)
}

/// Collect host filesystem free/total bytes plus image, home volume, and snapshot sizes.
pub fn collect_disk_metrics(cfg: &Config) -> DiskMetrics {
    let (host_free_bytes, host_total_bytes) = statvfs_bytes(&docker_root_dir());
    let docker_image_bytes = query_image_size_bytes(&cfg.image_name);

    let snapshot_bytes = list_managed_snapshots(&cfg.container_name, "snapshot")
        .ok()
        .unwrap_or_default()
        .into_iter()
        .map(|s| query_image_size_bytes(&s.id))
        .sum();

    // Query volume size from `docker system df -v --format '{{json .}}'` if available.
    let home_volume_bytes = query_volume_size_bytes(&cfg.home_volume).unwrap_or(0);

    DiskMetrics {
        host_free_bytes,
        host_total_bytes,
        docker_image_bytes,
        home_volume_bytes,
        snapshot_bytes,
    }
}

#[derive(Debug, Deserialize)]
struct DockerDfVolume {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Size")]
    size: String,
}

#[derive(Debug, Deserialize)]
struct DockerDfReport {
    #[serde(rename = "Volumes", default)]
    volumes: Vec<DockerDfVolume>,
}

fn query_volume_size_bytes(vol_name: &str) -> Option<u64> {
    let raw = DockerCli::run_capture(&[
        "system".to_string(),
        "df".to_string(),
        "-v".to_string(),
        "--format".to_string(),
        "{{json .}}".to_string(),
    ])
    .ok()?;
    let parsed: DockerDfReport = serde_json::from_str(raw.trim()).ok()?;
    let vol = parsed.volumes.into_iter().find(|v| v.name == vol_name)?;
    parse_human_bytes(&vol.size).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_docker_stats_formats() {
        let sample = r#"{"CPUPerc":"1.25%","MemUsage":"412.5MiB / 10GiB","NetIO":"12.4kB / 3.2MB"}"#;
        let m = parse_docker_stats_json(sample).unwrap();
        assert!((m.cpu_percent - 1.25).abs() < 1e-6);
        assert_eq!(m.mem_used_bytes, (412.5 * 1024.0 * 1024.0) as u64);
        assert_eq!(m.mem_limit_bytes, 10 * 1024 * 1024 * 1024);
        assert_eq!(m.net_rx, "12.4kB");
        assert_eq!(m.net_tx, "3.2MB");
    }
}
