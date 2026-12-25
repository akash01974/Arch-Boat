<script lang="ts">
  import { onMount } from 'svelte';
  import { Layers, Plus, RefreshCw, RotateCcw, Save, ShieldCheck, X } from '@lucide/svelte';
  import {
    api,
    type CheckResult,
    type Config,
    type LifecycleStatus,
    type SandboxSnapshotInfo,
  } from '../lib/api';

  let cfg = $state<Config | null>(null);
  let status = $state<LifecycleStatus | null>(null);
  let snapshots = $state<SandboxSnapshotInfo[]>([]);
  let secChecks = $state<CheckResult[]>([]);
  let snapName = $state('');
  let busy = $state(false);
  let message = $state('');
  let error = $state('');
  let showResetModal = $state(false);
  let purgeHome = $state(false);
  let confirmVol = $state('');

  function closeReset() {
    showResetModal = false;
    purgeHome = false;
    confirmVol = '';
    error = '';
  }
  let dialogEl = $state<HTMLDivElement>();

  async function refresh() {
    error = '';
    try {
      const [c, s, snaps, doc] = await Promise.all([
        api.getConfig(),
        api.getStatus(),
        api.sandboxListSnapshots(),
        api.getDoctorReport(),
      ]);
      cfg = c;
      status = s;
      snapshots = snaps;
      secChecks = doc.checks.filter((k) => k.id.startsWith('sec_'));
    } catch (e) {
      error = String(e);
    }
  }

  async function applyModeAndSandbox() {
    if (!cfg) return;
    busy = true;
    error = '';
    message = '';
    try {
      await api.sandboxApplyConfig(cfg.mode, cfg.sandbox);
      message = `Saved ${cfg.mode} mode settings. Use Settings → Apply & Recreate to update the container.`;
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function setMode(mode: Config['mode']) {
    if (!cfg) return;
    cfg.mode = mode;
    const locked = mode === 'hardened';
    const isolated = mode === 'isolated';
    Object.assign(cfg.sandbox, {
      network: locked ? 'disabled' : isolated ? 'proxy_only' : 'bridge',
      read_only_rootfs: locked,
      drop_all_caps: locked,
      add_caps: [],
      no_new_privileges: locked,
      // Match SandboxConfig::default() (Hardened preserves host desktop/audio/GPU) vs isolated_default() (none).
      allow_wayland: !isolated,
      allow_x11: !isolated,
      allow_audio: !isolated,
      allow_gpu: !isolated,
    });
    await applyModeAndSandbox();
  }

  async function createSnap() {
    if (!snapName.trim()) return;
    busy = true;
    error = '';
    message = '';
    try {
      const created = await api.sandboxCreateSnapshot(snapName.trim());
      snapName = '';
      message = `Created snapshot '${created.name}'.`;
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function restoreSnap(name: string) {
    busy = true;
    error = '';
    message = '';
    try {
      await api.sandboxRestoreSnapshot(name);
      message = `Restored snapshot '${name}' (preserved /home/dev).`;
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function confirmReset() {
    if (!cfg) return;
    busy = true;
    error = '';
    message = '';
    try {
      await api.sandboxResetEnv(purgeHome, purgeHome ? confirmVol.trim() : undefined);
      closeReset();
      message = 'Environment reset from base image.';
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    if (showResetModal) dialogEl?.focus();
  });

  function onKeydown(event: KeyboardEvent) {
    if (showResetModal && event.key === 'Escape' && !busy) closeReset();
  }

  onMount(refresh);
</script>

<svelte:window onkeydown={onKeydown} />

<div class="page-head">
  <div class="between">
    <div class="title-group">
      <h2>Sandbox &amp; Hardened Mode</h2>
      {#if cfg}<span class="muted count">{cfg.mode} mode</span>{/if}
    </div>
    <div class="row toolbar">
      <button onclick={refresh} disabled={busy} aria-busy={busy}>
        <RefreshCw size={15} aria-hidden="true" /> Refresh
      </button>
    </div>
  </div>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a VM or full security boundary. Docker
  isolation reduces risk, and shared Wayland/X11/PipeWire sockets increase host attack surface.
</div>

{#if error && !showResetModal}
  <div class="error-banner" role="alert">{error}</div>
{/if}
{#if message}
  <div class="card success-card" role="status">{message}</div>
{/if}

{#if cfg}
  <section class="section" aria-labelledby="mode-heading">
    <div class="section-head">
      <h3 id="mode-heading">Operating Mode</h3>
      <span class="badge" class:pass={cfg.mode === 'hardened'}>{cfg.mode.toUpperCase()}</span>
    </div>
    <div class="rows">
      <label class="row-item" for="sandbox-mode">
        <span class="row-text">
          <strong>Mode</strong>
          <span class="muted">Normal keeps host access; isolated and hardened tighten it</span>
        </span>
        <span class="row-control">
          <select id="sandbox-mode" aria-label="Operating mode" disabled={busy} value={cfg.mode} onchange={(e) => setMode(e.currentTarget.value as Config['mode'])}>
            <option value="normal">Normal</option>
            <option value="isolated">Isolated · writable</option>
            <option value="hardened">Hardened</option>
          </select>
        </span>
      </label>

      {#if cfg.mode !== 'normal'}
        <label class="row-item" for="sandbox-network">
          <span class="row-text">
            <strong>Sandbox Network</strong>
            <span class="muted">Offline, filtered, or bridge to the LAN</span>
          </span>
          <span class="row-control">
            <select id="sandbox-network" aria-label="Sandbox network" disabled={busy} bind:value={cfg.sandbox.network} onchange={() => queueMicrotask(applyModeAndSandbox)}>
              <option value="disabled">Offline</option>
              <option value="proxy_only">Filtered HTTP / HTTPS</option>
              <option value="bridge">Bridge · LAN accessible</option>
            </select>
          </span>
        </label>
      {/if}

      <div class="row-item">
        <span class="row-text">
          <strong>Persistent Data</strong>
          <span class="muted mono">{cfg.home_volume}</span>
        </span>
        <span class="row-control">
          <span class="badge" class:pass={status?.home_volume_exists}>{status?.home_volume_exists ? 'Present' : 'Not created'}</span>
        </span>
      </div>

      <div class="row-item">
        <span class="row-text">
          <strong>Reset Environment</strong>
          <span class="muted">Return the container to the base image</span>
        </span>
        <span class="row-control">
          <button class="danger" disabled={busy} onclick={() => (showResetModal = true)}>
            <RotateCcw size={14} aria-hidden="true" /> Reset Environment
          </button>
        </span>
      </div>
    </div>
  </section>

  <section class="section" aria-labelledby="limits-heading">
    <div class="section-head">
      <h3 id="limits-heading">Resource &amp; Filesystem Limits</h3>
      <button class="primary" disabled={busy} onclick={applyModeAndSandbox}>
        <Save size={15} aria-hidden="true" /> Save Limits
      </button>
    </div>
    <div class="rows">
      <label class="row-item" for="sandbox-memory">
        <span class="row-text">
          <strong>Memory Limit</strong>
          <span class="muted">Sandbox memory ceiling</span>
        </span>
        <span class="row-control">
          <input id="sandbox-memory" bind:value={cfg.sandbox.memory_limit} />
        </span>
      </label>

      <label class="row-item" for="sandbox-cpus">
        <span class="row-text">
          <strong>CPU Limit</strong>
          <span class="muted">Cores</span>
        </span>
        <span class="row-control">
          <input type="number" id="sandbox-cpus" step="0.5" min="0.5" max="64" bind:value={cfg.sandbox.cpus} />
        </span>
      </label>

      <label class="row-item" for="sandbox-pids">
        <span class="row-text">
          <strong>PIDs Limit</strong>
          <span class="muted">Maximum processes</span>
        </span>
        <span class="row-control">
          <input type="number" id="sandbox-pids" min="32" max="65536" bind:value={cfg.sandbox.pids_limit} />
        </span>
      </label>

      <div class="row-item">
        <span class="row-text">
          <strong>Read-only root filesystem</strong>
          <span class="muted">Writable exceptions: /tmp, /run, /home/dev. Hardened mode only.</span>
        </span>
        <span class="row-control">
          <label class="check-label">
            <input type="checkbox" disabled={cfg.mode !== 'hardened'} bind:checked={cfg.sandbox.read_only_rootfs} />
            Enabled
          </label>
        </span>
      </div>

      {#if cfg.mode === 'hardened'}
        <div class="row-item">
          <span class="row-text">
            <strong>Host Integrations (Hardened)</strong>
            <span class="muted">Disable individual host sockets/devices to tighten the Hardened attack surface</span>
          </span>
          <span class="row-control" style="flex-wrap: wrap;">
            <label class="check-label"><input type="checkbox" bind:checked={cfg.sandbox.allow_wayland} /> Wayland</label>
            <label class="check-label"><input type="checkbox" bind:checked={cfg.sandbox.allow_x11} /> X11</label>
            <label class="check-label"><input type="checkbox" bind:checked={cfg.sandbox.allow_audio} /> Audio</label>
            <label class="check-label"><input type="checkbox" bind:checked={cfg.sandbox.allow_gpu} /> GPU</label>
          </span>
        </div>
      {/if}
    </div>
  </section>

  <section class="section" aria-labelledby="snapshots-heading">
    <div class="section-head">
      <h3 id="snapshots-heading">Snapshots</h3>
      <span class="muted count">Rootfs recovery · preserves /home/dev</span>
    </div>
    <div class="card snap-card">
      <div class="snap-form">
        <input id="snap-name" bind:value={snapName} placeholder="Snapshot name (e.g. clean-base)" aria-label="Snapshot name" />
        <button class="primary" disabled={busy || !snapName.trim()} onclick={createSnap}>
          <Plus size={15} aria-hidden="true" /> Create Snapshot
        </button>
      </div>
      <div class="snap-list">
        {#each snapshots as snap}
          <div class="snap-row">
            <span class="row-text">
              <strong>{snap.name}</strong>
              <span class="muted mono">{snap.tag}</span>
            </span>
            <button disabled={busy} onclick={() => restoreSnap(snap.name)}>
              <RotateCcw size={14} aria-hidden="true" /> Restore
            </button>
          </div>
        {:else}
          <div class="muted empty">
            <Layers size={14} aria-hidden="true" /> No sandbox snapshots created yet.
          </div>
        {/each}
      </div>
    </div>
  </section>
{/if}

<section class="section" aria-labelledby="posture-heading">
  <div class="section-head">
    <h3 id="posture-heading">Security Posture Checks</h3>
    {#if secChecks.length > 0}<span class="muted count">{secChecks.length}</span>{/if}
  </div>
  <div class="rows">
    {#each secChecks as chk (chk.id)}
      <div class="row-item">
        <span class="row-text">
          <strong>{chk.name}</strong>
          <span class="muted">{chk.summary}</span>
        </span>
        <span class="row-control">
          <span
            class="badge"
            class:pass={chk.status === 'pass'}
            class:warn={chk.status === 'warn'}
            class:fail={chk.status === 'fail'}
          >
            {chk.status === 'not_applicable' ? 'N/A' : chk.status.toUpperCase()}
          </span>
        </span>
      </div>
    {:else}
      <div class="muted empty">
        <ShieldCheck size={14} aria-hidden="true" /> No posture checks reported.
      </div>
    {/each}
  </div>
</section>

{#if showResetModal && cfg}
  <div class="modal-backdrop">
    <div
      class="modal dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="reset-dialog-title"
      aria-describedby="reset-dialog-body"
      tabindex="-1"
      bind:this={dialogEl}
    >
      <div class="dialog-head between">
        <h3 id="reset-dialog-title">Confirm Environment Reset</h3>
        <button class="icon-btn" aria-label="Close reset dialog" onclick={closeReset} disabled={busy}>
          <X size={15} aria-hidden="true" />
        </button>
      </div>
      <p id="reset-dialog-body">
        This resets container <code>{cfg.container_name}</code> to <code>{cfg.image_name}</code>.
        Persistent <code>/home/dev</code> ({cfg.home_volume}) is preserved unless you erase it below.
      </p>
      {#if error}<div class="error-banner" role="alert">{error}</div>{/if}
      <label class="check-label purge-check">
        <input type="checkbox" bind:checked={purgeHome} />
        Also permanently erase persistent home volume ({cfg.home_volume})
      </label>
      {#if purgeHome}
        <input
          class="purge-input"
          bind:value={confirmVol}
          placeholder={`Type ${cfg.home_volume} to confirm`}
          aria-label={`Type ${cfg.home_volume} to confirm erasing the home volume`}
        />
      {/if}
      <div class="dialog-actions">
        <button onclick={closeReset}>Cancel</button>
        <button
          class="danger"
          disabled={busy || (purgeHome && confirmVol.trim() !== cfg.home_volume)}
          onclick={confirmReset}
        >
          Confirm Reset
        </button>
      </div>
    </div>
  </div>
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

  .section-head :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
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

  .row-control :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .snap-card {
    margin-bottom: 0;
  }

  .snap-form {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: 8px;
    padding-bottom: 12px;
    border-bottom: 1px solid var(--border);
  }

  .snap-form :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .snap-list {
    display: flex;
    flex-direction: column;
  }

  .snap-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 4px;
    border-bottom: 1px solid var(--border);
  }

  .snap-row :global(button) {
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
    max-width: 560px;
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

  .purge-check {
    margin-bottom: 12px;
    white-space: normal;
  }

  .purge-input {
    width: 100%;
    margin-bottom: 16px;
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

    .snap-row {
      flex-direction: column;
      align-items: flex-start;
      gap: 8px;
    }
  }
</style>
