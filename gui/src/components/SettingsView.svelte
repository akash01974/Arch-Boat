<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type Config } from '../lib/api';

  let cfg = $state<Config | null>(null);
  let hostPath = $state('');
  let containerPath = $state('');
  let readOnly = $state(false);
  let message = $state('');
  let error = $state('');

  async function load() {
    try {
      cfg = await api.getConfig();
    } catch (e) {
      error = String(e);
    }
  }

  async function save() {
    if (!cfg) return;
    error = '';
    message = '';
    try {
      await api.saveConfig(cfg);
      message = 'Saved configuration.';
      await load();
    } catch (e) {
      error = String(e);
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

  onMount(load);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Settings</h2>
  <button class="primary" onclick={save} disabled={!cfg}>Save Settings</button>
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
      <input bind:value={cfg.memory_limit} style="width: 100%;" />
    </label>
    <label>
      <div class="muted">SHM Size</div>
      <input bind:value={cfg.shm_size} style="width: 100%;" />
    </label>
    <label>
      <div class="muted">Max Snapshots</div>
      <input type="number" min="0" max="8" bind:value={cfg.max_snapshots} style="width: 100%;" />
    </label>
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
  </div>
{/if}
