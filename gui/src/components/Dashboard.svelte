<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, formatBytes, type Config, type LifecycleStatus, type MetricsSnapshot } from '../lib/api';

  let status = $state<LifecycleStatus | null>(null);
  let metrics = $state<MetricsSnapshot | null>(null);
  let cfg = $state<Config | null>(null);
  let busy = $state(false);
  let message = $state('');
  let error = $state('');
  let showPurgeModal = $state(false);
  let confirmText = $state('');

  let timer: ReturnType<typeof setInterval> | null = null;

  async function refresh() {
    try {
      const [s, m, c] = await Promise.all([api.getStatus(), api.getMetrics(), api.getConfig()]);
      status = s;
      metrics = m;
      cfg = c;
    } catch (e) {
      error = String(e);
    }
  }

  function startPolling() {
    if (timer !== null || document.visibilityState !== 'visible') return;
    refresh();
    timer = setInterval(refresh, 3000);
  }

  function stopPolling() {
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  function onVisibilityChange() {
    if (document.visibilityState === 'visible') {
      startPolling();
    } else {
      stopPolling();
    }
  }

  async function runAction(action: 'start' | 'stop' | 'update' | 'rebuild' | 'enter') {
    busy = true;
    error = '';
    message = '';
    try {
      message = await api.lifecycleAction(action);
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function destroyWithPurge() {
    if (!cfg) return;
    busy = true;
    error = '';
    try {
      message = await api.lifecycleAction('destroy', confirmText.trim());
      showPurgeModal = false;
      confirmText = '';
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    startPolling();
    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('focus', startPolling);
    window.addEventListener('blur', stopPolling);
  });

  onDestroy(() => {
    stopPolling();
    document.removeEventListener('visibilitychange', onVisibilityChange);
    window.removeEventListener('focus', startPolling);
    window.removeEventListener('blur', stopPolling);
  });

  const memPct = $derived(
    metrics?.container && metrics.container.mem_limit_bytes > 0
      ? Math.min(100, (metrics.container.mem_used_bytes / metrics.container.mem_limit_bytes) * 100)
      : 0,
  );
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Dashboard</h2>
  <button onclick={refresh} disabled={busy}>Refresh</button>
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}
{#if message}
  <div class="card" style="border-color: var(--accent);">{message}</div>
{/if}

<div class="card">
  <div class="between">
    <div class="row">
      <strong>Container:</strong>
      <span
        class="badge"
        class:pass={status?.container_running}
        class:warn={status?.container_exists && !status?.container_running}
        class:fail={!status?.container_exists}
      >
        {status?.container_exists ? status.container_status : 'missing'}
      </span>
      {#if status?.gpu_mode}
        <span class="badge">GPU: {status.gpu_mode}</span>
      {/if}
      {#if status}
        <span class="muted">Commits: {status.commit_count} | Snapshots: {status.snapshot_count}</span>
      {/if}
    </div>
    <div class="row">
      <button class="primary" disabled={busy || status?.container_running} onclick={() => runAction('start')}>
        Start
      </button>
      <button disabled={busy || !status?.container_running} onclick={() => runAction('stop')}>
        Stop
      </button>
      <button disabled={busy || !status?.container_exists} onclick={() => runAction('enter')}>
        Enter Terminal
      </button>
      <button disabled={busy || !status?.container_exists} onclick={() => runAction('update')}>
        Update Packages
      </button>
      <button class="danger" disabled={busy || !status?.container_exists} onclick={() => (showPurgeModal = true)}>
        Destroy + Purge Home
      </button>
    </div>
  </div>
</div>

<div class="grid-3">
  <div class="card">
    <div class="muted">CPU Usage</div>
    <div style="font-size: 22px; font-weight: 600; margin-top: 4px;">
      {metrics?.container ? `${metrics.container.cpu_percent.toFixed(1)}%` : 'Stopped'}
    </div>
    <div class="bar"><span style="width: {Math.min(100, metrics?.container?.cpu_percent ?? 0)}%;"></span></div>
  </div>

  <div class="card">
    <div class="muted">Memory Usage</div>
    <div style="font-size: 22px; font-weight: 600; margin-top: 4px;">
      {metrics?.container
        ? `${formatBytes(metrics.container.mem_used_bytes)} / ${formatBytes(metrics.container.mem_limit_bytes)}`
        : 'Stopped'}
    </div>
    <div class="bar"><span style="width: {memPct}%;"></span></div>
  </div>

  <div class="card">
    <div class="muted">Host Free Disk / Image</div>
    <div style="font-size: 22px; font-weight: 600; margin-top: 4px;">
      {metrics ? `${formatBytes(metrics.disk.host_free_bytes)} free` : '...'}
    </div>
    <div class="muted" style="margin-top: 6px;">
      Image: {formatBytes(metrics?.disk.docker_image_bytes ?? 0)} | Volume: {formatBytes(metrics?.disk.home_volume_bytes ?? 0)}
    </div>
  </div>
</div>

{#if showPurgeModal && cfg}
  <div class="modal-backdrop">
    <div class="modal">
      <h3 style="margin-top: 0; color: var(--danger);">Confirm Home Volume Deletion</h3>
      <p>
        This will destroy the container and permanently erase <code>/home/dev</code> in volume
        <code>{cfg.home_volume}</code>. Type <strong>{cfg.home_volume}</strong> to confirm:
      </p>
      <input bind:value={confirmText} placeholder={cfg.home_volume} style="width: 100%; margin-bottom: 14px;" />
      <div class="row" style="justify-content: flex-end;">
        <button onclick={() => { showPurgeModal = false; confirmText = ''; }}>Cancel</button>
        <button
          class="danger"
          disabled={busy || confirmText.trim() !== cfg.home_volume}
          onclick={destroyWithPurge}
        >
          Confirm Destroy
        </button>
      </div>
    </div>
  </div>
{/if}
