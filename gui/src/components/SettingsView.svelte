<script lang="ts">
  import { onMount } from 'svelte';
  import {
    AppWindow,
    ChevronRight,
    Cpu,
    Folder,
    FolderOpen,
    HardDrive,
    MemoryStick,
    Minus,
    Monitor,
    Plus,
    Power,
    RotateCcw,
    Save,
    Scaling,
    Settings,
    Shield,
    Trash,
    X,
  } from '@lucide/svelte';
  import {
    api,
    type Config,
    type HostResources,
    type LifecycleStatus,
    type QuickFolder,
  } from '../lib/api';

  let { openSetup }: { openSetup?: () => void } = $props();

  const DISPLAY_SCALES = [100, 125, 150, 175, 200] as const;
  const RESOLUTIONS = [
    '1280x720',
    '1280x800',
    '1366x768',
    '1600x900',
    '1920x1080',
    '1920x1200',
    '2560x1440',
    '2560x1600',
    '3840x2160',
  ] as const;

  let cfg = $state<Config | null>(null);
  let status = $state<LifecycleStatus | null>(null);
  let host = $state<HostResources>({ total_ram_gb: 16, cpu_cores: 8 });
  let quickFolders = $state<QuickFolder[]>([]);
  let hostPath = $state('');
  let containerPath = $state('');
  let readOnly = $state(false);
  let message = $state('');
  let error = $state('');
  let saving = $state(false);
  let applying = $state(false);
  let showApply = $state(false);
  let confirmName = $state('');
  let confirmSensitive = $state(false);
  let sensitiveWarnings = $state<string[]>([]);
  let dialogEl = $state<HTMLDivElement>();

  function parseGigabytes(raw: string): number | null {
    const m = raw.trim().match(/^(\d+(?:\.\d+)?)\s*[gG][bB]?$/);
    return m ? Number(m[1]) : null;
  }

  function formatGigabytes(gb: number): string {
    const rounded = Math.round(gb * 2) / 2;
    return `${rounded}g`;
  }

  const activeMemoryStr = $derived(
    cfg ? (cfg.mode === 'normal' ? cfg.memory_limit : cfg.sandbox.memory_limit) : '10g',
  );
  const activeMemoryGb = $derived(parseGigabytes(activeMemoryStr));
  const shmGb = $derived(cfg ? parseGigabytes(cfg.shm_size) : 2);
  const activeCpus = $derived(
    cfg ? (cfg.mode === 'normal' ? cfg.cpus : cfg.sandbox.cpus) : null,
  );

  function setMemoryGb(value: string) {
    if (!cfg) return;
    const n = Number(value);
    if (!Number.isFinite(n) || n <= 0) return;
    const clamped = Math.min(Math.max(n, 1), Math.max(host.total_ram_gb, 64));
    const formatted = formatGigabytes(clamped);
    if (cfg.mode === 'normal') {
      cfg.memory_limit = formatted;
    } else {
      cfg.sandbox.memory_limit = formatted;
    }
  }

  function setShmGb(value: string) {
    if (!cfg) return;
    const n = Number(value);
    if (!Number.isFinite(n) || n <= 0) return;
    cfg.shm_size = formatGigabytes(Math.min(Math.max(n, 0.5), 16));
  }

  function setCpuCores(value: string) {
    if (!cfg) return;
    const target = cfg.mode === 'normal' ? cfg : cfg.sandbox;
    if (value.trim() === '') {
      target.cpus = null;
      return;
    }
    const n = Number(value);
    if (!Number.isFinite(n) || n <= 0) return;
    target.cpus = Math.min(Math.max(n, 0.5), Math.max(host.cpu_cores, 64));
  }

  function stepAppScale(delta: number) {
    if (!cfg) return;
    const current = cfg.app_scale_percent || 100;
    cfg.app_scale_percent = Math.min(250, Math.max(75, current + delta));
  }

  function setAppScale(value: string) {
    if (!cfg) return;
    const n = Math.round(Number(value));
    if (!Number.isFinite(n)) return;
    cfg.app_scale_percent = Math.min(250, Math.max(75, n));
  }

  async function onDisplayScaleChange(next: number) {
    if (!cfg) return;
    error = '';
    message = '';
    try {
      const applied = await api.desktopSetScale(next);
      cfg.desktop.scale_percent = applied;
      message = `Display scaling set to ${applied}%.`;
    } catch (e) {
      error = String(e);
    }
  }

  async function onResolutionChange(next: string) {
    if (!cfg || !next) return;
    error = '';
    message = '';
    try {
      await api.desktopSetResolution(next);
      cfg.desktop.resolution = next;
      message = `Desktop resolution set to ${next}.`;
    } catch (e) {
      error = String(e);
    }
  }

  function isQuickFolderEnabled(qf: QuickFolder): boolean {
    if (!cfg) return false;
    return cfg.shared_folders.some(
      (f) => f.host_path === qf.host_path || f.container_path === qf.container_path,
    );
  }

  function toggleQuickFolder(qf: QuickFolder) {
    if (!cfg || cfg.mode !== 'normal') return;
    if (isQuickFolderEnabled(qf)) {
      cfg.shared_folders = cfg.shared_folders.filter(
        (f) => f.host_path !== qf.host_path && f.container_path !== qf.container_path,
      );
    } else {
      cfg.shared_folders = [
        ...cfg.shared_folders,
        { host_path: qf.host_path, container_path: qf.container_path, read_only: false },
      ];
    }
  }

  async function load() {
    error = '';
    try {
      const [c, s, h, qf] = await Promise.all([
        api.getConfig(),
        api.getStatus(),
        api.getHostResources().catch(() => ({ total_ram_gb: 16, cpu_cores: 8 })),
        api.listQuickFolders().catch(() => [] as QuickFolder[]),
      ]);
      cfg = c;
      status = s;
      host = h;
      quickFolders = qf;
    } catch (e) {
      error = String(e);
    }
  }

  async function saveOnly() {
    if (!cfg) return;
    error = '';
    message = '';
    sensitiveWarnings = [];
    saving = true;
    try {
      await api.saveConfig(cfg);
      message = 'Saved configuration (no container recreate).';
      await load();
    } catch (e) {
      error = String(e);
    } finally {
      saving = false;
    }
  }

  function openApply() {
    if (!cfg) return;
    error = '';
    message = '';
    sensitiveWarnings = [];
    confirmName = '';
    confirmSensitive = false;
    showApply = true;
  }

  async function applyAndRecreate() {
    if (!cfg) return;
    error = '';
    message = '';
    applying = true;
    try {
      const msg = await api.applyConfigAndRecreate(cfg, confirmSensitive, confirmName.trim());
      showApply = false;
      message = msg;
      await load();
    } catch (e) {
      const s = String(e);
      if (s.includes('SENSITIVE_FOLDERS|')) {
        const raw = s.split('SENSITIVE_FOLDERS|')[1] || '';
        sensitiveWarnings = raw.split(' || ').filter(Boolean);
        error = 'Sensitive folders detected. Confirm below to proceed.';
      } else {
        error = s;
      }
    } finally {
      applying = false;
    }
  }

  async function toggleAutostart() {
    if (!cfg) return;
    error = '';
    try {
      const next = !cfg.autostart;
      await api.setAutostart(next);
      cfg.autostart = next;
      message = next ? 'Autostart enabled.' : 'Autostart disabled.';
    } catch (e) {
      error = String(e);
    }
  }

  function addFolder() {
    if (!cfg || !hostPath.trim() || !containerPath.trim()) return;
    cfg.shared_folders = [
      ...cfg.shared_folders,
      { host_path: hostPath.trim(), container_path: containerPath.trim(), read_only: readOnly },
    ];
    hostPath = '';
    containerPath = '';
    readOnly = false;
  }

  function removeFolder(idx: number) {
    if (!cfg) return;
    cfg.shared_folders = cfg.shared_folders.filter((_, i) => i !== idx);
  }

  function closeApply() {
    showApply = false;
    error = '';
    sensitiveWarnings = [];
  }

  function onModeChange(mode: Config['mode']) {
    if (!cfg) return;
    cfg.mode = mode;
    if (mode === 'isolated') {
      cfg.sandbox.network = 'proxy_only';
      cfg.sandbox.allow_wayland = false;
      cfg.sandbox.allow_x11 = false;
      cfg.sandbox.allow_audio = false;
      cfg.sandbox.allow_gpu = false;
      cfg.sandbox.read_only_rootfs = false;
      cfg.sandbox.drop_all_caps = false;
      cfg.sandbox.no_new_privileges = false;
    } else if (mode === 'hardened') {
      cfg.sandbox.network = 'disabled';
      cfg.sandbox.allow_wayland = true;
      cfg.sandbox.allow_x11 = true;
      cfg.sandbox.allow_audio = true;
      cfg.sandbox.allow_gpu = true;
      cfg.sandbox.read_only_rootfs = true;
      cfg.sandbox.drop_all_caps = true;
      cfg.sandbox.no_new_privileges = true;
    } else {
      cfg.sandbox.network = 'bridge';
    }
  }

  $effect(() => {
    if (showApply) dialogEl?.focus();
  });

  function onKeydown(event: KeyboardEvent) {
    if (showApply && event.key === 'Escape' && !applying) closeApply();
  }

  onMount(load);
</script>

<svelte:window onkeydown={onKeydown} />

<div class="page-head">
  <div class="between">
    <div class="breadcrumb">
      <span class="crumb-root">ArchBoat</span>
      <ChevronRight size={16} class="crumb-sep" aria-hidden="true" />
      <Settings size={18} class="crumb-icon" aria-hidden="true" />
      <h2>Configuration</h2>
      {#if cfg}<span class="badge">{cfg.mode}</span>{/if}
      {#if status?.needs_reconciliation}<span class="badge warn">recreate pending</span>{/if}
    </div>
    <div class="row toolbar">
      <button onclick={saveOnly} disabled={!cfg || saving || applying} aria-busy={saving}>
        <Save size={15} aria-hidden="true" /> {saving ? 'Saving...' : 'Save'}
      </button>
      {#if status && !status.container_exists && openSetup}
        <button class="primary" onclick={openSetup} disabled={saving || applying}>
          <Plus size={15} aria-hidden="true" /> Create Container
        </button>
      {:else}
        <button class="primary" onclick={openApply} disabled={!cfg || saving || applying}>
          <RotateCcw size={15} aria-hidden="true" /> Apply &amp; Recreate
        </button>
      {/if}
    </div>
  </div>
</div>

{#if error && !showApply}
  <div class="error-banner" role="alert">{error}</div>
{/if}
{#if message}
  <div class="card success-card" role="status">{message}</div>
{/if}

{#if cfg}
  <section class="cfg-section" aria-labelledby="container-heading">
    <h3 id="container-heading" class="section-label">Container</h3>
    <div class="cfg-stack">
      <div class="cfg-row">
        <div class="cfg-lead">
          <MemoryStick size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="memory-limit">RAM Allocation</label>
            <span class="muted">
              {cfg.mode === 'normal' ? 'Memory allocated to the Arch Linux container' : 'Sandbox memory ceiling'} · Host: {host.total_ram_gb} GB
            </span>
          </div>
        </div>
        <div class="cfg-control">
          {#if activeMemoryGb !== null}
            <div class="unit-field">
              <input
                id="memory-limit"
                type="number"
                class="unit-input"
                min="1"
                max={Math.max(host.total_ram_gb, 64)}
                step="1"
                value={activeMemoryGb}
                onchange={(e) => setMemoryGb(e.currentTarget.value)}
              />
              <span class="unit-label">GB</span>
            </div>
          {:else if cfg.mode !== 'normal'}
            <input id="memory-limit" class="unit-input wide" bind:value={cfg.sandbox.memory_limit} />
          {:else}
            <input id="memory-limit" class="unit-input wide" bind:value={cfg.memory_limit} placeholder="e.g. 10g" />
          {/if}
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <Cpu size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="cpu-limit">CPU Cores</label>
            <span class="muted">
              How many CPU cores are allocated to the container (empty = all {host.cpu_cores} host threads)
            </span>
          </div>
        </div>
        <div class="cfg-control">
          <div class="unit-field">
            <input
              id="cpu-limit"
              type="number"
              class="unit-input"
              min="0.5"
              max={Math.max(host.cpu_cores, 64)}
              step="0.5"
              placeholder="Auto"
              value={activeCpus ?? ''}
              oninput={(e) => setCpuCores(e.currentTarget.value)}
            />
            <span class="unit-label">Cores</span>
          </div>
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <HardDrive size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="shm-size">Shared Memory (SHM)</label>
            <span class="muted">Size of <code>/dev/shm</code> used by browsers, Wayland, and desktop apps</span>
          </div>
        </div>
        <div class="cfg-control">
          {#if shmGb !== null}
            <div class="unit-field">
              <input
                id="shm-size"
                type="number"
                class="unit-input"
                min="0.5"
                max="16"
                step="0.5"
                value={shmGb}
                onchange={(e) => setShmGb(e.currentTarget.value)}
              />
              <span class="unit-label">GB</span>
            </div>
          {:else}
            <input id="shm-size" class="unit-input wide" bind:value={cfg.shm_size} />
          {/if}
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <Power size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <strong>Auto Start Container</strong>
            <span class="muted">Automatically start ArchBoat on login via <code>systemd --user</code></span>
          </div>
        </div>
        <div class="cfg-control">
          <button
            type="button"
            class="switch"
            class:on={cfg.autostart}
            role="switch"
            aria-checked={cfg.autostart}
            aria-label="Auto Start Container"
            onclick={toggleAutostart}
          >
            <span class="switch-thumb"></span>
          </button>
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <Shield size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="operating-mode">Operating Mode</label>
            <span class="muted">
              Normal integrates with host display &amp; folders; Isolated and Hardened restrict access
            </span>
          </div>
        </div>
        <div class="cfg-control">
          <select
            id="operating-mode"
            class="cfg-select"
            bind:value={cfg.mode}
            onchange={(e) => onModeChange(e.currentTarget.value as Config['mode'])}
          >
            <option value="normal">Normal</option>
            <option value="isolated">Isolated (proxy-only)</option>
            <option value="hardened">Hardened (locked down)</option>
          </select>
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <RotateCcw size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="max-snapshots">Rollback Snapshots</label>
            <span class="muted">
              Retained rootfs snapshots (0–8) · Runtime:
              <span class="runtime-inline" class:live={status?.container_running}>{status?.container_status ?? 'unknown'}</span>
            </span>
          </div>
        </div>
        <div class="cfg-control">
          <div class="unit-field">
            <input
              id="max-snapshots"
              type="number"
              class="unit-input"
              min="0"
              max="8"
              bind:value={cfg.max_snapshots}
            />
            <span class="unit-label">Max</span>
          </div>
        </div>
      </div>
    </div>
  </section>

  <section class="cfg-section" aria-labelledby="display-heading">
    <h3 id="display-heading" class="section-label">Display &amp; Scaling</h3>
    <div class="cfg-stack">
      <div class="cfg-row">
        <div class="cfg-lead">
          <Scaling size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="display-scale">Display Scaling</label>
            <span class="muted">
              Controls virtual desktop UI scaling (applies live on Hyprland/Sway; on restart for X11)
            </span>
          </div>
        </div>
        <div class="cfg-control">
          <select
            id="display-scale"
            class="cfg-select compact"
            value={cfg.desktop.scale_percent}
            onchange={(e) => void onDisplayScaleChange(Number(e.currentTarget.value))}
          >
            {#if !DISPLAY_SCALES.includes(cfg.desktop.scale_percent as (typeof DISPLAY_SCALES)[number])}
              <option value={cfg.desktop.scale_percent}>{cfg.desktop.scale_percent}%</option>
            {/if}
            {#each DISPLAY_SCALES as pct}
              <option value={pct}>{pct}%</option>
            {/each}
          </select>
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <AppWindow size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="app-scale">Application Scaling</label>
            <span class="muted">
              Controls scaling for launched GTK, Qt, and exported container apps (<code>75%</code>–<code>250%</code>)
            </span>
          </div>
        </div>
        <div class="cfg-control">
          <div class="stepper">
            <button
              type="button"
              class="step-btn"
              aria-label="Decrease application scaling"
              disabled={cfg.app_scale_percent <= 75}
              onclick={() => stepAppScale(-10)}
            >
              <Minus size={14} aria-hidden="true" />
            </button>
            <input
              id="app-scale"
              type="number"
              class="step-input"
              min="75"
              max="250"
              step="5"
              value={cfg.app_scale_percent}
              onchange={(e) => setAppScale(e.currentTarget.value)}
            />
            <button
              type="button"
              class="step-btn"
              aria-label="Increase application scaling"
              disabled={cfg.app_scale_percent >= 250}
              onclick={() => stepAppScale(10)}
            >
              <Plus size={14} aria-hidden="true" />
            </button>
          </div>
        </div>
      </div>

      <div class="cfg-row">
        <div class="cfg-lead">
          <Monitor size={20} class="cfg-icon" aria-hidden="true" />
          <div class="cfg-copy">
            <label for="desktop-res">Desktop Resolution</label>
            <span class="muted">Default virtual display framebuffer size for the private desktop</span>
          </div>
        </div>
        <div class="cfg-control">
          <select
            id="desktop-res"
            class="cfg-select compact"
            value={cfg.desktop.resolution}
            onchange={(e) => void onResolutionChange(e.currentTarget.value)}
          >
            {#if !RESOLUTIONS.includes(cfg.desktop.resolution as (typeof RESOLUTIONS)[number])}
              <option value={cfg.desktop.resolution}>{cfg.desktop.resolution.replace('x', '×')}</option>
            {/if}
            {#each RESOLUTIONS as res}
              <option value={res}>{res.replace('x', '×')}</option>
            {/each}
          </select>
        </div>
      </div>
    </div>
  </section>

  <section class="cfg-section" aria-labelledby="folders-heading">
    <div class="section-head-row">
      <h3 id="folders-heading" class="section-label">Shared Folders</h3>
      <span class="muted section-hint">
        {cfg.mode === 'normal'
          ? 'Home root (~) stays isolated for security; share specific subfolders below'
          : 'Mounted in Normal mode only'}
      </span>
    </div>

    <div class="cfg-stack">
      {#each quickFolders.filter((q) => q.exists) as qf}
        {@const enabled = isQuickFolderEnabled(qf)}
        <div class="cfg-row">
          <div class="cfg-lead">
            <FolderOpen size={20} class="cfg-icon" aria-hidden="true" />
            <div class="cfg-copy">
              <strong>Shared {qf.label} Folder</strong>
              <span class="muted">
                Access <code>~/{qf.label}</code> inside ArchBoat at <code>{qf.container_path}</code>
              </span>
            </div>
          </div>
          <div class="cfg-control">
            <button
              type="button"
              class="switch"
              class:on={enabled}
              role="switch"
              aria-checked={enabled}
              aria-label={`Share ${qf.label} folder`}
              disabled={cfg.mode !== 'normal'}
              onclick={() => toggleQuickFolder(qf)}
            >
              <span class="switch-thumb"></span>
            </button>
          </div>
        </div>
      {/each}

      <div class="card folder-card">
        <div class="folder-form">
          <input id="host-path" bind:value={hostPath} placeholder="Host path (e.g. /home/user/Work)" aria-label="Host path" />
          <input id="container-path" bind:value={containerPath} placeholder="Container path (e.g. /home/dev/Work)" aria-label="Container path" />
          <label class="check-label" for="read-only">
            <input type="checkbox" id="read-only" bind:checked={readOnly} /> Read-only
          </label>
          <button class="primary" onclick={addFolder} disabled={!hostPath.trim() || !containerPath.trim()}>
            <Plus size={15} aria-hidden="true" /> Add
          </button>
        </div>
        <div class="folder-list">
          {#each cfg.shared_folders as f, i}
            <div class="folder-row">
              <span class="mono folder-path">{f.host_path} &rarr; {f.container_path} <span class="muted">({f.read_only ? 'ro' : 'rw'})</span></span>
              <button class="danger" aria-label={`Remove shared folder ${f.host_path}`} onclick={() => removeFolder(i)}>
                <Trash size={14} aria-hidden="true" /> Remove
              </button>
            </div>
          {/each}
          {#if cfg.shared_folders.length === 0}
            <div class="muted empty">
              <Folder size={14} aria-hidden="true" /> No shared folders configured.
            </div>
          {/if}
        </div>
      </div>
    </div>
  </section>

  <div class="notice">
    <strong>Security Notice:</strong> ArchBoat is not a security sandbox; membership in the host
    <code>docker</code> group is equivalent to <code>root</code> on the host.
  </div>

  {#if showApply}
    <div class="modal-backdrop">
      <div
        class="modal dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="apply-dialog-title"
        aria-describedby="apply-dialog-body"
        tabindex="-1"
        bind:this={dialogEl}
      >
        <div class="dialog-head between">
          <h3 id="apply-dialog-title">Apply config and recreate container</h3>
          <button class="icon-btn" aria-label="Close apply dialog" onclick={closeApply} disabled={applying}>
            <X size={15} aria-hidden="true" />
          </button>
        </div>
        <p id="apply-dialog-body">
          This will <strong>recreate</strong> <code>{cfg.container_name}</code> to apply resource, mode and folder
          changes. ArchBoat snapshots the filesystem and keeps the home volume <code>{cfg.home_volume}</code>.
          Save your work first: running applications close and unsaved changes are lost.
          {#if cfg.mode === 'normal'}Programs and startup files from the container can reach Normal mode integrations and shared folders.{/if}
        </p>
        {#if error}<div class="error-banner" role="alert">{error}</div>{/if}
        {#if sensitiveWarnings.length > 0}
          <div class="error-banner" role="alert">
            <strong>Sensitive folders detected</strong>
            {#each sensitiveWarnings as w}
              <div class="sensitive-line">{w}</div>
            {/each}
            <label class="check-label confirm-check">
              <input type="checkbox" bind:checked={confirmSensitive} />
              I understand these paths may expose sensitive host data to the container.
            </label>
          </div>
        {/if}
        <label class="confirm-block" for="confirm-name">
          <span class="muted">Type <code>{cfg.container_name}</code> to confirm</span>
          <input id="confirm-name" bind:value={confirmName} placeholder={cfg.container_name} />
        </label>
        <div class="dialog-actions">
          <button onclick={closeApply} disabled={applying}>Cancel</button>
          <button class="danger" onclick={applyAndRecreate} disabled={applying || confirmName.trim() !== cfg.container_name || (sensitiveWarnings.length > 0 && !confirmSensitive)}>
            {applying ? 'Applying...' : 'Apply & Recreate'}
          </button>
        </div>
      </div>
    </div>
  {/if}
{/if}

<style>
  .page-head {
    margin-bottom: 20px;
  }

  .breadcrumb {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .crumb-root {
    font-size: 20px;
    font-weight: 600;
    color: var(--muted);
  }

  .breadcrumb :global(.crumb-sep) {
    color: var(--muted);
    opacity: 0.7;
  }

  .breadcrumb :global(.crumb-icon) {
    color: var(--accent);
  }

  h2 {
    margin: 0;
    font-size: 22px;
  }

  .toolbar {
    gap: 8px;
  }

  .toolbar :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }

  .success-card {
    border-color: var(--accent);
    padding: 10px 14px;
    margin-bottom: 16px;
  }

  .cfg-section {
    margin-bottom: 26px;
  }

  .section-head-row {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    margin-bottom: 8px;
  }

  .section-label {
    margin: 0 0 8px 2px;
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
    letter-spacing: 0.03em;
  }

  .section-head-row .section-label {
    margin-bottom: 0;
  }

  .section-hint {
    font-size: 12px;
  }

  .cfg-stack {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .cfg-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 14px 18px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 8px;
    transition: border-color 140ms ease;
  }

  .cfg-row:hover {
    border-color: #3d5673;
  }

  .cfg-lead {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    min-width: 0;
  }

  .cfg-lead :global(.cfg-icon) {
    color: var(--accent);
    margin-top: 1px;
    flex: none;
  }

  .cfg-copy {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }

  .cfg-copy label,
  .cfg-copy strong {
    font-size: 14px;
    font-weight: 600;
    color: var(--text);
  }

  .cfg-copy .muted {
    font-size: 12px;
  }

  .cfg-copy code {
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 1px 5px;
    font-size: 11px;
    color: var(--text);
  }

  .runtime-inline {
    font-weight: 600;
    color: #e3b341;
  }

  .runtime-inline.live {
    color: #56d364;
  }

  .cfg-control {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    flex: none;
  }

  /* WinBoat-inspired right-aligned numeric box + unit suffix */
  .unit-field {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .unit-input {
    width: 68px;
    min-height: 34px;
    padding: 4px 10px;
    text-align: right;
    font-variant-numeric: tabular-nums;
    font-size: 14px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-bottom: 2px solid #567396;
    border-radius: 5px;
    color: var(--text);
  }

  .unit-input.wide {
    width: 110px;
  }

  .unit-input:focus {
    outline: none;
    border-color: var(--accent);
    border-bottom-color: var(--accent);
  }

  .unit-label {
    font-size: 13px;
    color: var(--muted);
    min-width: 40px;
  }

  .cfg-select {
    min-width: 170px;
    min-height: 34px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--text);
  }

  .cfg-select.compact {
    min-width: 112px;
  }

  /* Pill toggle switch */
  .switch {
    position: relative;
    width: 42px;
    height: 24px;
    min-height: 24px;
    padding: 0;
    border-radius: 999px;
    background: var(--bg);
    border: 1px solid var(--border);
    cursor: pointer;
    transition: background-color 150ms ease, border-color 150ms ease;
  }

  .switch.on {
    background: rgba(112, 196, 255, 0.24);
    border-color: var(--accent);
  }

  .switch-thumb {
    position: absolute;
    top: 3px;
    left: 3px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--muted);
    transition: transform 150ms ease, background-color 150ms ease;
  }

  .switch.on .switch-thumb {
    transform: translateX(18px);
    background: var(--accent);
  }

  /* Stepper control (- 100 +) */
  .stepper {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .step-btn {
    width: 32px;
    height: 32px;
    min-height: 32px;
    padding: 0;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: 5px;
  }

  .step-input {
    width: 64px;
    min-height: 32px;
    padding: 4px 8px;
    text-align: center;
    font-variant-numeric: tabular-nums;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-bottom: 2px solid #567396;
    border-radius: 5px;
    color: var(--text);
  }

  .step-input:focus {
    outline: none;
    border-color: var(--accent);
  }

  .folder-card {
    margin-bottom: 0;
  }

  .folder-form {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto auto;
    align-items: center;
    gap: 8px;
    padding-bottom: 12px;
    border-bottom: 1px solid var(--border);
  }

  .folder-form :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 12px;
    color: var(--muted);
    white-space: nowrap;
  }

  .folder-list {
    display: flex;
    flex-direction: column;
  }

  .folder-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 4px;
    border-bottom: 1px solid var(--border);
  }

  .folder-row:last-child {
    border-bottom: none;
  }

  .folder-path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .folder-row :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .empty {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 4px 0;
    font-size: 13px;
  }

  .dialog {
    max-width: 720px;
  }

  .dialog-head {
    align-items: flex-start;
    gap: 12px;
    margin-bottom: 16px;
  }

  .dialog-head h3 {
    margin: 0;
    font-size: 15px;
  }

  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 4px;
  }

  .dialog p {
    margin: 0 0 16px;
    font-size: 13px;
  }

  .sensitive-line {
    margin-top: 4px;
  }

  .confirm-check {
    margin-top: 8px;
    white-space: normal;
  }

  .confirm-block {
    display: block;
    margin-bottom: 16px;
  }

  .confirm-block span {
    display: block;
    margin-bottom: 4px;
    font-size: 12px;
  }

  .confirm-block input {
    width: 100%;
  }

  .dialog-actions {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 8px;
    border-top: 1px solid var(--border);
    padding-top: 12px;
  }

  @media (max-width: 820px) {
    .page-head .between {
      align-items: flex-start;
      flex-direction: column;
      gap: 12px;
    }

    .cfg-row {
      flex-direction: column;
      align-items: flex-start;
    }

    .cfg-control {
      width: 100%;
      justify-content: flex-start;
    }

    .folder-form {
      grid-template-columns: minmax(0, 1fr);
    }

    .folder-row {
      flex-direction: column;
      align-items: flex-start;
      gap: 8px;
    }
  }
</style>
