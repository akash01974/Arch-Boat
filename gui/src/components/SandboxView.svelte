<script lang="ts">
  import { onMount } from 'svelte';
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
    Object.assign(cfg.sandbox, {
      network: locked ? 'disabled' : mode === 'isolated' ? 'proxy_only' : 'bridge', read_only_rootfs: locked,
      drop_all_caps: locked, add_caps: [], no_new_privileges: locked,
      allow_wayland: false, allow_x11: false, allow_audio: false, allow_gpu: false,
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
      showResetModal = false;
      purgeHome = false;
      confirmVol = '';
      message = 'Environment reset from base image.';
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  onMount(refresh);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Sandbox & Hardened Mode</h2>
  <button onclick={refresh} disabled={busy}>Refresh</button>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a VM or full security boundary. Docker
  isolation reduces risk, and shared Wayland/X11/PipeWire sockets increase host attack surface.
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}
{#if message}
  <div class="card" style="border-color: var(--accent);">{message}</div>
{/if}

{#if cfg}
  <div class="card">
    <div class="between">
      <div>
        <strong>Operating Mode:</strong>
        <span class="badge" class:pass={cfg.mode === 'hardened'}>
          {cfg.mode.toUpperCase()}
        </span>
        <span class="muted" style="margin-left: 8px;">
          Persistent Data ({cfg.home_volume}): {status?.home_volume_exists ? 'Present' : 'Not created'}
        </span>
      </div>
      <div class="row">
        <select aria-label="Operating mode" disabled={busy} value={cfg.mode} onchange={(e) => setMode(e.currentTarget.value as Config['mode'])}>
          <option value="normal">Normal</option>
          <option value="isolated">Isolated · writable</option>
          <option value="hardened">Hardened</option>
        </select>
        {#if cfg.mode !== 'normal'}
          <select aria-label="Sandbox network" disabled={busy} bind:value={cfg.sandbox.network} onchange={() => queueMicrotask(applyModeAndSandbox)}>
            <option value="disabled">Offline</option>
            <option value="proxy_only">Filtered HTTP / HTTPS</option>
            <option value="bridge">Bridge · LAN accessible</option>
          </select>
        {/if}
        <button class="danger" disabled={busy} onclick={() => (showResetModal = true)}>
          Reset Environment
        </button>
      </div>
    </div>
  </div>

  <div class="card">
    <div class="between" style="margin-bottom: 10px;">
      <strong>Resource & Filesystem Limits</strong>
      <button class="primary" disabled={busy} onclick={applyModeAndSandbox}>Save Limits</button>
    </div>
    <div class="grid-3">
      <label>
        <div class="muted">Memory Limit</div>
        <input bind:value={cfg.sandbox.memory_limit} style="width: 100%;" />
      </label>
      <label>
        <div class="muted">CPU Limit (cores)</div>
        <input type="number" step="0.5" min="0.5" max="64" bind:value={cfg.sandbox.cpus} style="width: 100%;" />
      </label>
      <label>
        <div class="muted">PIDs Limit</div>
        <input type="number" min="32" max="65536" bind:value={cfg.sandbox.pids_limit} style="width: 100%;" />
      </label>
    </div>
    <div class="row" style="margin-top: 10px;">
      <label class="row" style="gap: 6px;">
        <input type="checkbox" disabled={cfg.mode !== 'hardened'} bind:checked={cfg.sandbox.read_only_rootfs} />
        Read-only root filesystem (writable /tmp, /run, /home/dev)
      </label>
    </div>
  </div>

  <div class="card">
    <h3 style="margin-top: 0;">Snapshots (Rootfs Recovery, Preserves /home/dev)</h3>
    <div class="row" style="margin-bottom: 10px;">
      <input bind:value={snapName} placeholder="Snapshot name (e.g. clean-base)" style="flex: 1;" />
      <button class="primary" disabled={busy || !snapName.trim()} onclick={createSnap}>
        Create Snapshot
      </button>
    </div>
    {#if snapshots.length === 0}
      <div class="muted">No sandbox snapshots created yet.</div>
    {:else}
      {#each snapshots as snap}
        <div class="between" style="padding: 6px 0; border-bottom: 1px solid var(--border);">
          <div>
            <strong>{snap.name}</strong>
            <span class="muted mono" style="margin-left: 8px;">{snap.tag}</span>
          </div>
          <button disabled={busy} onclick={() => restoreSnap(snap.name)}>Restore</button>
        </div>
      {/each}
    {/if}
  </div>
{/if}

<div class="card">
  <h3 style="margin-top: 0;">Security Posture Checks</h3>
  {#each secChecks as chk (chk.id)}
    <div class="between" style="padding: 6px 0; border-bottom: 1px solid var(--border);">
      <div>
        <strong>{chk.name}</strong>
        <div class="muted">{chk.summary}</div>
      </div>
      <span
        class="badge"
        class:pass={chk.status === 'Pass'}
        class:warn={chk.status === 'Warn'}
        class:fail={chk.status === 'Fail'}
      >
        {chk.status === 'NotApplicable' ? 'N/A' : chk.status.toUpperCase()}
      </span>
    </div>
  {/each}
</div>

{#if showResetModal && cfg}
  <div class="modal-backdrop">
    <div class="modal">
      <h3 style="margin-top: 0;">Confirm Environment Reset</h3>
      <p>
        This resets container <code>{cfg.container_name}</code> to <code>{cfg.image_name}</code>.
        Persistent <code>/home/dev</code> ({cfg.home_volume}) is preserved unless you check erase below.
      </p>
      <label class="row" style="gap: 6px; margin-bottom: 10px;">
        <input type="checkbox" bind:checked={purgeHome} />
        Also permanently erase persistent home volume ({cfg.home_volume})
      </label>
      {#if purgeHome}
        <input
          bind:value={confirmVol}
          placeholder={`Type ${cfg.home_volume} to confirm`}
          style="width: 100%; margin-bottom: 12px;"
        />
      {/if}
      <div class="row" style="justify-content: flex-end;">
        <button onclick={() => { showResetModal = false; purgeHome = false; confirmVol = ''; }}>Cancel</button>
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
