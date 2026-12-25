import { Channel, invoke } from '@tauri-apps/api/core';

export interface CheckResult {
  id: string;
  name: string;
  status: 'pass' | 'warn' | 'fail' | 'not_applicable';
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

export interface SetupProgress {
  phase: string;
  message: string;
  percent: number;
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
  disk: DiskMetrics | null;
}

export interface SharedFolder {
  host_path: string;
  container_path: string;
  read_only: boolean;
}

export type OperatingMode = 'normal' | 'isolated' | 'hardened';
export type NetworkMode = 'bridge' | 'proxy_only' | 'disabled';

export interface SandboxConfig {
  network: NetworkMode;
  read_only_rootfs: boolean;
  pids_limit: number;
  memory_limit: string;
  cpus: number | null;
  storage_limit: string | null;
  drop_all_caps: boolean;
  add_caps: string[];
  no_new_privileges: boolean;
  seccomp_profile: string;
  apparmor_profile: string | null;
  allow_wayland: boolean;
  allow_x11: boolean;
  allow_audio: boolean;
  allow_gpu: boolean;
}

export interface SandboxSnapshotInfo {
  name: string;
  id: string;
  tag: string;
  created_at_epoch: number;
}

export interface DesktopConfig {
  wm: string;
  render_node: boolean;
  custom_packages: string[];
  custom_command: string[];
  enabled: boolean;
  resolution: string;
  scale_percent: number;
  use_prime: boolean;
}

export interface HostResources {
  total_ram_gb: number;
  cpu_cores: number;
}

export interface QuickFolder {
  label: string;
  host_path: string;
  container_path: string;
  exists: boolean;
}

export interface Config {
  container_name: string;
  image_name: string;
  home_volume: string;
  memory_limit: string;
  shm_size: string;
  cpus: number | null;
  autostart: boolean;
  app_scale_percent: number;
  max_snapshots: number;
  max_commit_layers: number;
  shared_folders: SharedFolder[];
  prime_apps: Record<string, boolean>;
  exported_apps: string[];
  unexported_apps: string[];
  mode: OperatingMode;
  sandbox: SandboxConfig;
  desktop: DesktopConfig;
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
  icon_data_url?: string | null;
  launch_count?: number;
  last_used_epoch?: number;
  source?: string;
}

export interface CustomApp {
  id: string;
  name: string;
  exec_argv: string[];
  icon?: string | null;
  prime: boolean;
  launch_count?: number;
  last_used_epoch?: number;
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

export interface DesktopStatus {
  installed: boolean;
  manifest_current: boolean;
  healthy: boolean;
  health_issue: string | null;
  active_wm: string | null;
  running: boolean;
  socket_ready: boolean;
  host_socket_path: string | null;
  resolution: string;
  backend: string;
  gpu_renderer: string | null;
  audio_ready: boolean;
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

// A tab can be destroyed while its connect is in flight. Serialize only
// lifecycle operations across mounts, keeping frame and input traffic independent.
let bridgeQueue = Promise.resolve();
function bridgeAction<T>(action: () => Promise<T>): Promise<T> {
  const next = bridgeQueue.then(action);
  bridgeQueue = next.then(() => {}, () => {});
  return next;
}

export const api = {
  getDoctorReport: () => invoke<DoctorReport>('get_doctor_report'),
  getStatus: () => invoke<LifecycleStatus>('get_status'),
  getMetrics: (includeDisk = true) => invoke<MetricsSnapshot>('get_metrics', { includeDisk }),
  lifecycleAction: (
    action: 'create' | 'start' | 'stop' | 'update' | 'rebuild' | 'destroy' | 'enter',
    confirmName?: string,
  ) => invoke<string>('lifecycle_action', { action, confirmName: confirmName ?? null }),
  setupCreate: (
    memoryLimit: string,
    cpus: number | null,
    mode: OperatingMode,
    restorePackages: boolean,
    onProgress: (p: SetupProgress) => void,
  ) => {
    const channel = new Channel<SetupProgress>();
    channel.onmessage = onProgress;
    return invoke<string>('setup_create', { memoryLimit, cpus, mode, restorePackages, onProgress: channel });
  },
  applyConfigAndRecreate: (cfg: Config, confirmSensitive: boolean, confirmName: string) =>
    invoke<string>('apply_config_and_recreate', { cfg, confirmSensitive, confirmName }),
  listApps: () => invoke<ContainerApp[]>('list_apps'),
  launchApp: (appId: string, prime: boolean) => invoke<void>('launch_app', { appId, prime }),
  toggleAppExport: (appId: string, exported: boolean) =>
    invoke<boolean>('toggle_app_export', { appId, exported }),
  toggleAppPrime: (appId: string, prime: boolean) =>
    invoke<void>('toggle_app_prime', { appId, prime }),
  listCustomApps: () => invoke<CustomApp[]>('list_custom_apps'),
  upsertCustomApp: (app: CustomApp) => invoke<CustomApp>('upsert_custom_app', { app }),
  removeCustomApp: (appId: string) => invoke<boolean>('remove_custom_app', { appId }),
  launchCustomApp: (appId: string, prime: boolean) => invoke<void>('launch_custom_app', { appId, prime }),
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
  getHostResources: () => invoke<HostResources>('get_host_resources'),
  listQuickFolders: () => invoke<QuickFolder[]>('list_quick_folders'),
  saveConfig: (cfg: Config) => invoke<void>('save_config', { cfg }),
  setAutostart: (enabled: boolean) => invoke<void>('set_autostart', { enabled }),
  sandboxListSnapshots: () => invoke<SandboxSnapshotInfo[]>('sandbox_list_snapshots'),
  sandboxCreateSnapshot: (name: string) =>
    invoke<SandboxSnapshotInfo>('sandbox_create_snapshot', { name }),
  sandboxRestoreSnapshot: (name: string) =>
    invoke<void>('sandbox_restore_snapshot', { name }),
  sandboxResetEnv: (purgeHome: boolean, confirmName?: string) =>
    invoke<void>('sandbox_reset_env', { purgeHome, confirmName: confirmName ?? null }),
  sandboxApplyConfig: (mode: OperatingMode, sandbox: SandboxConfig) =>
    invoke<void>('sandbox_apply_config', { mode, sandbox }),
  readHostClipboard: () => invoke<string | null>("read_host_clipboard"),
  writeHostClipboard: (text: string) => invoke<void>("write_host_clipboard", { text }),
  desktopStatus: () => invoke<DesktopStatus>('desktop_status'),
  desktopInstall: () => invoke<void>('desktop_install'),
  desktopUninstall: () => invoke<void>('desktop_uninstall'),
  desktopTerminal: () => invoke<void>('desktop_terminal'),
  desktopStart: () => invoke<void>('desktop_start'),
  desktopStop: () => invoke<void>('desktop_stop'),
  desktopRestart: () => invoke<void>('desktop_restart'),
  desktopSetResolution: (resolution: string) =>
    invoke<void>('desktop_set_resolution', { resolution }),
  desktopSetScale: (scalePercent: number) =>
    invoke<number>('desktop_set_scale', { scalePercent }),
  desktopPassthroughStatus: () =>
    invoke<{ available: boolean; active: boolean }>('desktop_passthrough_status'),
  desktopSetPassthrough: (enabled: boolean) =>
    invoke<boolean>('desktop_set_passthrough', { enabled }),
  desktopSetPrime: (usePrime: boolean) => invoke<void>('desktop_set_prime', { usePrime }),
  desktopInitialTab: () => invoke<'desktop' | 'dashboard'>('desktop_initial_tab'),
  desktopConnection: (onData: (data: ArrayBuffer) => void, onError: (reason: string) => void) => {
    let consumed = 0;
    const channel = new Channel<ArrayBuffer>((data) => {
      if (!(data instanceof ArrayBuffer)) {
        onError('Invalid desktop stream data');
        return;
      }
      onData(data);
      // Release the Rust reader in batches. The receive window is 4 MiB.
      consumed += data.byteLength;
      if (consumed >= 512 * 1024) {
        void invoke<void>('desktop_acknowledge', { id: channel.id, bytes: consumed })
          .catch(err => onError(String(err)));
        consumed = 0;
      }
    });
    return {
      connect: (localCursor: boolean) =>
        bridgeAction(() => invoke<boolean>('desktop_connect', { channel, localCursor })),
      send: (data: Uint8Array) => invoke<void>('desktop_send', data, {
        headers: { 'X-ArchBoat-Channel': String(channel.id) },
      }),
      disconnect: () => bridgeAction(() => invoke<void>('desktop_disconnect', { id: channel.id })),
    };
  },
  desktopSetFullscreen: (fullscreen: boolean) =>
    invoke<boolean>('desktop_set_fullscreen', { fullscreen }),
  desktopIsFullscreen: () => invoke<boolean>('desktop_is_fullscreen'),
  desktopWorkArea: () =>
    invoke<{ logical_width: number; logical_height: number; scale_factor: number }>(
      'desktop_work_area',
    ),
};
