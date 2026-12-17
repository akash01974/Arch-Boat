<script lang="ts">
  import { onMount } from 'svelte';
  import { Folder, Plus, RotateCcw, Save, Trash, X } from '@lucide/svelte';
  import { api, type Config, type LifecycleStatus } from '../lib/api';

  let cfg = $state<Config | null>(null);
  let status = $state<LifecycleStatus | null>(null);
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

  async function load() {
    error = '';
    try {
      const [c, s] = await Promise.all([api.getConfig(), api.getStatus()]);
      cfg = c;
      status = s;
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
      cfg.sandbox.allow_wayland = false;
      cfg.sandbox.allow_x11 = false;
      cfg.sandbox.allow_audio = false;
      cfg.sandbox.allow_gpu = false;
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
    if (showApply && event.key === 'Escape' && !applying) showApply = false;
  }

  onMount(load);
</script>

<svelte:window onkeydown={onKeydown} />

<div class="page-head">
  <div class="between">
    <div class="title-group">
      <h2>Settings</h2>
      {#if cfg}<span class="muted count">{cfg.mode} mode</span>{/if}
    </div>
    <div class="row toolbar">
      <button onclick={saveOnly} disabled={!cfg || saving || applying} aria-busy={saving}>
        <Save size={15} aria-hidden="true" /> {saving ? 'Saving...' : 'Save'}
      </button>
      <button class="primary" onclick={openApply} disabled={!cfg || saving || applying}>
        <RotateCcw size={15} aria-hidden="true" /> Apply &amp; Recreate
      </button>
    </div>
  </div>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a security sandbox; membership in the host
  <code>docker</code> group is equivalent to <code>root</code> on the host.
</div>

{#if error && !showApply}
  <div class="error-banner" role="alert">{error}</div>
{/if}
{#if message}
  <div class="card success-card" role="status">{message}</div>
{/if}

{#if cfg}
  <section class="section" aria-labelledby="resources-heading">
    <div class="section-head">
      <h3 id="resources-heading">Resources</h3>
    </div>
    <div class="rows">
      <label class="row-item" for="memory-limit">
        <span class="row-text">
          <strong>Memory Limit</strong>
          <span class="muted">{cfg.mode === 'normal' ? 'Total container memory' : 'Sandbox memory ceiling'}</span>
        </span>
        <span class="row-control">
          {#if cfg.mode !== 'normal'}
            <input id="memory-limit" bind:value={cfg.sandbox.memory_limit} />
          {:else}
            <input id="memory-limit" bind:value={cfg.memory_limit} placeholder="e.g. 10g" />
          {/if}
        </span>
      </label>

      <label class="row-item" for="cpu-limit">
        <span class="row-text">
          <strong>CPU Limit</strong>
          <span class="muted">Cores; empty uses the host</span>
        </span>
        <span class="row-control">
          <input type="number" id="cpu-limit" min="0.5" max="64" step="0.5" value={(cfg.mode === 'normal' ? cfg.cpus : cfg.sandbox.cpus) ?? ''} oninput={(e) => { const v = e.currentTarget.value; const target = cfg!.mode === 'normal' ? cfg! : cfg!.sandbox; target.cpus = v === '' ? null : Number(v); }} />
        </span>
      </label>

      <label class="row-item" for="shm-size">
        <span class="row-text">
          <strong>SHM Size</strong>
          <span class="muted">Shared memory for GUI apps</span>
        </span>
        <span class="row-control">
          <input id="shm-size" bind:value={cfg.shm_size} />
        </span>
      </label>

      <label class="row-item" for="max-snapshots">
        <span class="row-text">
          <strong>Max Snapshots</strong>
          <span class="muted">0 to 8 retained rootfs snapshots</span>
        </span>
        <span class="row-control">
          <input type="number" id="max-snapshots" min="0" max="8" bind:value={cfg.max_snapshots} />
        </span>
      </label>

      <label class="row-item" for="operating-mode">
        <span class="row-text">
          <strong>Operating Mode</strong>
          <span class="muted">Normal keeps host access; hardened locks down</span>
        </span>
        <span class="row-control">
          <select id="operating-mode" bind:value={cfg.mode} onchange={(e) => onModeChange(e.currentTarget.value as Config['mode'])}>
            <option value="normal">Normal</option>
            <option value="isolated">Isolated (writable, proxy-only)</option>
            <option value="hardened">Hardened (locked down)</option>
          </select>
        </span>
      </label>

      <div class="row-item">
        <span class="row-text">
          <strong>Current runtime</strong>
          <span class="muted">Live container state</span>
        </span>
        <span class="row-control">
          <span class="badge" class:pass={status?.container_running} class:warn={status?.container_exists && !status?.container_running}>{status?.container_status ?? 'unknown'}</span>
          {#if status?.needs_reconciliation}
            <span class="badge warn">config drift</span>
          {/if}
        </span>
      </div>
    </div>
  </section>

  <section class="section" aria-labelledby="integration-heading">
    <div class="section-head">
      <h3 id="integration-heading">System Integration</h3>
    </div>
    <div class="rows">
      <div class="row-item">
        <span class="row-text">
          <strong>Autostart</strong>
          <span class="muted">systemd --user unit; waits for the graphical session and live sockets</span>
        </span>
        <span class="row-control">
          <button aria-pressed={cfg.autostart} onclick={toggleAutostart}>
            {cfg.autostart ? 'Disable Autostart' : 'Enable Autostart'}
          </button>
        </span>
      </div>
    </div>
  </section>

  <section class="section" aria-labelledby="folders-heading">
    <div class="section-head">
      <h3 id="folders-heading">Shared Folders</h3>
      {#if cfg.mode !== 'normal'}
        <span class="muted count">Mounted in Normal mode only</span>
      {/if}
    </div>
    <div class="card folder-card">
      <div class="folder-form">
        <input id="host-path" bind:value={hostPath} placeholder="Host path (e.g. /home/user/Projects)" aria-label="Host path" />
        <input id="container-path" bind:value={containerPath} placeholder="Container path (e.g. /home/dev/Projects)" aria-label="Container path" />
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
  </section>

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
          <button class="icon-btn" aria-label="Close apply dialog" onclick={() => (showApply = false)} disabled={applying}>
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
          <button onclick={() => (showApply = false)} disabled={applying}>Cancel</button>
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
    margin-bottom: 16px;
  }

  .title-group {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }

  h2 {
    margin: 0;
    font-size: 24px;
  }

  .count {
    font-size: 12px;
  }

  .toolbar {
    gap: 8px;
  }

  .toolbar :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .success-card {
    border-color: var(--accent);
  }

  .section {
    margin-bottom: 24px;
  }

  .section-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
    padding: 0 4px 8px;
    border-bottom: 1px solid var(--border);
  }

  .section-head h3 {
    margin: 0;
    font-size: 13px;
    letter-spacing: 0.02em;
  }

  .rows {
    display: flex;
    flex-direction: column;
  }

  .row-item {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 280px);
    align-items: center;
    gap: 12px;
    padding: 12px 4px;
    border-bottom: 1px solid var(--border);
  }

  .row-text {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .row-text strong {
    font-size: 13px;
  }

  .row-text .muted {
    font-size: 12px;
  }

  .row-control {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    min-width: 0;
  }

  .row-control :global(input),
  .row-control :global(select) {
    width: 100%;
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

    .toolbar {
      width: 100%;
    }

    .row-item {
      grid-template-columns: minmax(0, 1fr);
      gap: 8px;
    }

    .row-control {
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
