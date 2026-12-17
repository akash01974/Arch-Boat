<script lang="ts">
  import { onMount } from 'svelte';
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

  onMount(load);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Settings</h2>
  <div class="row">
    <button onclick={saveOnly} disabled={!cfg || saving || applying}>{saving ? 'Saving...' : 'Save'}</button>
    <button class="primary" onclick={openApply} disabled={!cfg || saving || applying}>Apply &amp; Recreate</button>
  </div>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a security sandbox; membership in the host
  <code>docker</code> group is equivalent to <code>root</code> on the host.
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}
{#if message}
  <div class="card" style="border-color: var(--ok);">{message}</div>
{/if}

{#if cfg}
  <div class="card grid-3">
    <label>
      <div class="muted">Memory Limit</div>
      {#if cfg.mode !== 'normal'}
        <input bind:value={cfg.sandbox.memory_limit} style="width: 100%;" />
      {:else}
      <input bind:value={cfg.memory_limit} style="width: 100%;" placeholder="e.g. 10g" />
      {/if}
    </label>
    <label>
      <div class="muted">CPU Limit (cores, empty = host)</div>
      <input type="number" min="0.5" max="64" step="0.5" value={(cfg.mode === 'normal' ? cfg.cpus : cfg.sandbox.cpus) ?? ''} oninput={(e) => { const v = e.currentTarget.value; const target = cfg!.mode === 'normal' ? cfg! : cfg!.sandbox; target.cpus = v === '' ? null : Number(v); }} style="width: 100%;" />
    </label>
    <label>
      <div class="muted">Operating Mode</div>
      <select bind:value={cfg.mode} onchange={(e) => onModeChange(e.currentTarget.value as Config['mode'])} style="width: 100%;">
        <option value="normal">Normal</option>
        <option value="isolated">Isolated (writable, proxy-only)</option>
        <option value="hardened">Hardened (locked down)</option>
      </select>
    </label>
  </div>

  <div class="card grid-3">
    <label>
      <div class="muted">SHM Size</div>
      <input bind:value={cfg.shm_size} style="width: 100%;" />
    </label>
    <label>
      <div class="muted">Max Snapshots</div>
      <input type="number" min="0" max="8" bind:value={cfg.max_snapshots} style="width: 100%;" />
    </label>
    <div>
      <div class="muted">Current runtime</div>
      <div style="margin-top: 6px;">
        <span class="badge" class:pass={status?.container_running} class:warn={status?.container_exists && !status?.container_running}>{status?.container_status ?? 'unknown'}</span>
        {#if status?.needs_reconciliation}
          <span class="badge warn" style="margin-left: 6px;">config drift</span>
        {/if}
      </div>
    </div>
  </div>

  <div class="card between">
    <div>
      <strong>Autostart (systemd --user)</strong>
      <div class="muted">Disabled by default; waits for graphical-session.target and live sockets.</div>
    </div>
    <button onclick={toggleAutostart}>
      {cfg.autostart ? 'Disable Autostart' : 'Enable Autostart'}
    </button>
  </div>

  <div class="card">
    <h3 style="margin-top: 0;">Shared Folders</h3>
    {#if cfg.mode !== 'normal'}<p>These folders are only mounted in Normal mode.</p>{/if}
    <div class="row" style="margin-bottom: 10px;">
      <input bind:value={hostPath} placeholder="Host path (e.g. /home/user/Projects)" style="flex: 1;" />
      <input bind:value={containerPath} placeholder="Container path (e.g. /home/dev/Projects)" style="flex: 1;" />
      <label class="row" style="gap: 6px;">
        <input type="checkbox" bind:checked={readOnly} />
        RO
      </label>
      <button onclick={addFolder}>Add</button>
    </div>
    {#each cfg.shared_folders as f, i}
      <div class="between" style="padding: 6px 0; border-bottom: 1px solid var(--border);">
        <span class="mono">{f.host_path} -&gt; {f.container_path} {f.read_only ? '(ro)' : '(rw)'}</span>
        <button class="danger" onclick={() => removeFolder(i)}>Remove</button>
      </div>
    {/each}
    {#if cfg.shared_folders.length === 0}
      <div class="muted">No shared folders configured.</div>
    {/if}
  </div>

  {#if showApply}
    <div class="modal-backdrop">
      <div class="modal" style="max-width: 720px;">
        <h3 style="margin-top: 0;">Apply config and recreate container</h3>
        <p>
          This will <strong>recreate</strong> <code>{cfg.container_name}</code> to apply resource/mode/folder changes.
          ArchBoat snapshots the filesystem and keeps the home volume <code>{cfg.home_volume}</code>.
          Save your work first. Running applications will close and unsaved changes may be lost.
          {#if cfg.mode === 'normal'}Programs and startup files from the container can access Normal mode integrations and shared folders.{/if}
        </p>
        {#if error}<div class="error-banner">{error}</div>{/if}
        {#if sensitiveWarnings.length > 0}
          <div class="error-banner" style="margin-bottom: 10px;">
            <strong>Sensitive folders detected</strong>
            {#each sensitiveWarnings as w}
              <div style="margin-top: 4px;">{w}</div>
            {/each}
            <label class="row" style="gap: 8px; margin-top: 10px;">
              <input type="checkbox" bind:checked={confirmSensitive} />
              I understand these paths may expose sensitive host data to the container.
            </label>
          </div>
        {/if}
        <label style="display:block; margin-bottom: 12px;">
          <div class="muted" style="margin-bottom: 4px;">Type <code>{cfg.container_name}</code> to confirm</div>
          <input bind:value={confirmName} placeholder={cfg.container_name} style="width: 100%;" />
        </label>
        <div class="row" style="justify-content: flex-end;">
          <button onclick={() => (showApply = false)} disabled={applying}>Cancel</button>
          <button class="danger" onclick={applyAndRecreate} disabled={applying || confirmName.trim() !== cfg.container_name || (sensitiveWarnings.length > 0 && !confirmSensitive)}>
            {applying ? 'Applying...' : 'Apply & Recreate'}
          </button>
        </div>
      </div>
    </div>
  {/if}
{/if}
