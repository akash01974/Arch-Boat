import { invoke } from '@tauri-apps/api/core';

export interface CheckResult {
  id: string;
  name: string;
  status: 'Pass' | 'Warn' | 'Fail';
  summary: string;
  details: string[];
  fix: string | null;
}

export interface DoctorReport {
  checks: CheckResult[];
  security_notice: string;
  has_failures: boolean;
  has_warnings: boolean;
}

export interface LifecycleStatus {
  container_exists: boolean;
  container_running: boolean;
  container_status: string;
  restart_policy: string | null;
  gpu_mode: string | null;
  commit_count: number;
  snapshot_count: number;
  home_volume_exists: boolean;
  home_volume_managed: boolean;
  needs_reconciliation: boolean;
  stale_mount_reason: string | null;
  autostart_enabled: boolean;
}

export interface ContainerMetrics {
  cpu_percent: number;
  mem_used_bytes: number;
  mem_limit_bytes: number;
  net_rx: string;
  net_tx: string;
}

export interface DiskMetrics {
  host_free_bytes: number;
  host_total_bytes: number;
  docker_image_bytes: number;
  home_volume_bytes: number;
  snapshot_bytes: number;
}

export interface MetricsSnapshot {
  container: ContainerMetrics | null;
  disk: DiskMetrics;
}

export interface SharedFolder {
  host_path: string;
  container_path: string;
  read_only: boolean;
}

export interface Config {
  container_name: string;
  image_name: string;
  home_volume: string;
  memory_limit: string;
  shm_size: string;
  cpus: number | null;
  autostart: boolean;
  max_snapshots: number;
  max_commit_layers: number;
  shared_folders: SharedFolder[];
  prime_apps: Record<string, boolean>;
  exported_apps: string[];
  unexported_apps: string[];
}

export interface DesktopEntry {
  entry_type: string;
  name: string;
  generic_name: string | null;
  comment: string | null;
  exec: string;
  icon: string | null;
  categories: string | null;
  startup_wm_class: string | null;
  mime_type: string | null;
  no_display: boolean;
  hidden: boolean;
  terminal: boolean;
}

export interface ContainerApp {
  app_id: string;
  container_desktop_path: string;
  entry: DesktopEntry;
  exported: boolean;
  prime: boolean;
}

export interface PacmanSearchEntry {
  repo: string;
  name: string;
  version: string;
  installed: boolean;
  description: string;
}

export interface AurSearchEntry {
  name: string;
  version: string;
  description: string;
  out_of_date: number | null;
  num_votes: number;
}

export interface PackagesManifest {
  pacman: string[];
  aur: string[];
}

export interface AurDepReport {
  satisfied_installed: string[];
  available_in_repos: string[];
  missing_aur_deps: string[];
}

export interface AurPreview {
  pkgname: string;
  pkgbuild: string;
  install_script: string | null;
  dep_report: AurDepReport;
}

export function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx++;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export const api = {
  getDoctorReport: () => invoke<DoctorReport>('get_doctor_report'),
  getStatus: () => invoke<LifecycleStatus>('get_status'),
  getMetrics: () => invoke<MetricsSnapshot>('get_metrics'),
  lifecycleAction: (
    action: 'create' | 'start' | 'stop' | 'update' | 'rebuild' | 'destroy' | 'enter',
    confirmName?: string,
  ) => invoke<string>('lifecycle_action', { action, confirmName: confirmName ?? null }),
  listApps: () => invoke<ContainerApp[]>('list_apps'),
  launchApp: (appId: string, prime: boolean) => invoke<void>('launch_app', { appId, prime }),
  toggleAppExport: (appId: string, exported: boolean) =>
    invoke<boolean>('toggle_app_export', { appId, exported }),
  toggleAppPrime: (appId: string, prime: boolean) =>
    invoke<void>('toggle_app_prime', { appId, prime }),
  getPackagesManifest: () => invoke<PackagesManifest>('get_packages_manifest'),
  searchPackages: (query: string, aur: boolean) =>
    invoke<{ pacman: PacmanSearchEntry[]; aur: AurSearchEntry[] }>('search_packages', {
      query,
      aur,
    }),
  installPacman: (pkgs: string[]) => invoke<PackagesManifest>('install_pacman', { pkgs }),
  removePackage: (pkgs: string[]) => invoke<PackagesManifest>('remove_package', { pkgs }),
  previewAur: (pkgname: string) => invoke<AurPreview>('preview_aur', { pkgname }),
  installReviewedAur: (preview: AurPreview) =>
    invoke<PackagesManifest>('install_reviewed_aur', { preview }),
  getLogs: (lines: number) => invoke<string[]>('get_logs', { lines }),
  getConfig: () => invoke<Config>('get_config'),
  saveConfig: (cfg: Config) => invoke<void>('save_config', { cfg }),
  setAutostart: (enabled: boolean) => invoke<void>('set_autostart', { enabled }),
};
