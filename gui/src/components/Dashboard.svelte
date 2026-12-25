<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, formatBytes, type Config, type LifecycleStatus, type MetricsSnapshot } from '../lib/api';

  let status = $state<LifecycleStatus | null>(null);
  let metrics = $state<MetricsSnapshot | null>(null);
  let cfg = $state<Config | null>(null);
  let busy = $state(false);
  let message = $state('');
  let error = $state('');
  let purge: HTMLDialogElement;
  let {
    openDesktop,
    openSetup,
    onStatusChange,
  }: {
    openDesktop: () => void;
    openSetup: () => void;
    onStatusChange?: () => void;
  } = $props();
  import { Monitor, Terminal, RefreshCw, Play, Plus, Square, Cpu, MemoryStick, HardDrive, ArrowUpCircle, Trash2 } from "@lucide/svelte";
  let confirmText = $state('');

  let timer: ReturnType<typeof setTimeout> | null = null;
  let polling = false;
  let refreshing = false;

  async function refresh(includeDisk = true) {
    if (refreshing) return;
    refreshing = true;
    try {
      const [s, m, c] = await Promise.all([
        api.getStatus(),
        api.getMetrics(includeDisk),
        includeDisk || !cfg ? api.getConfig() : Promise.resolve(cfg),
      ]);
      status = s;
      metrics = {
        container: m.container,
        disk: m.disk ?? metrics?.disk ?? null,
      };
      cfg = c;
      error = '';
    } catch (e) {
      error = String(e);
    } finally {
      refreshing = false;
    }
  }

  function scheduleNext() {
    if (!polling || document.visibilityState !== 'visible') return;
    timer = setTimeout(async () => {
      timer = null;
      await refresh(false);
      scheduleNext();
    }, 3000);
  }

  function startPolling() {
    if (polling || document.visibilityState !== 'visible') return;
    polling = true;
    void refresh(true).then(() => scheduleNext());
  }

  function stopPolling() {
    polling = false;
    if (timer !== null) {
      clearTimeout(timer);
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
      onStatusChange?.();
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
      purge.close();
      confirmText = '';
      await refresh();
      onStatusChange?.();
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
  const running = $derived(status?.container_running);
  const disk = $derived(metrics?.disk);
</script>

<header class="between">
  <h2>Dashboard</h2>
  <button onclick={() => refresh(true)} disabled={busy}><RefreshCw size={16}/>Refresh</button>
</header>
{#if error}<div class="error-banner" role="alert">{error}</div>{/if}
{#if message}<p role="status">{message}</p>{/if}

<section class="overview">
  <div class="identity">
    <div class="row">
      <h3>{cfg?.container_name ?? 'Arch Linux'}</h3>
      <span class="state" class:running>{!status ? 'Checking…' : status.container_exists ? status.container_status : 'Missing'}</span>
    </div>
    <p class="muted">{cfg?.image_name ?? '…'} · {cfg?.mode ?? '…'} mode</p>
    <div class="row">
      {#if status && !status.container_exists}
        <button class="primary" disabled={busy} onclick={openSetup}><Plus size={16}/>Create container</button>
      {:else if running}
        <button class="primary" disabled={busy} onclick={openDesktop}><Monitor size={16}/>Open desktop</button>
      {:else}
        <button class="primary" disabled={busy || !status} onclick={() => runAction('start')}><Play size={16}/>Start container</button>
      {/if}
      <button disabled={busy || !status?.container_exists} onclick={() => runAction('enter')}><Terminal size={16}/>Terminal</button>
      {#if running}
        <button disabled={busy} onclick={() => runAction('stop')}><Square size={14}/>Stop</button>
      {/if}
    </div>
  </div>
  <button class="preview" onclick={() => (status?.container_exists ? openDesktop() : openSetup())} aria-label={status?.container_exists ? 'View desktop' : 'Create container'}>
    <img src="/harbor.png" alt="" />
    <span>{cfg?.desktop.wm ?? 'Desktop'} · {cfg?.desktop.resolution ?? 'Auto'}</span>
  </button>
</section>

<div class="columns">
  <section>
    <h3>Resources</h3>
    <div class="card">
      <div class="between"><span class="row"><Cpu size={16}/>CPU</span>
        {metrics?.container ? metrics.container.cpu_percent.toFixed(1) + '%' : '—'}</div>
      <div class="bar"><span style:width={Math.min(100, metrics?.container?.cpu_percent ?? 0) + '%'}></span></div>
      <div class="between"><span class="row"><MemoryStick size={16}/>Memory</span>
        {metrics?.container ? formatBytes(metrics.container.mem_used_bytes) + ' / ' + formatBytes(metrics.container.mem_limit_bytes) : '—'}</div>
      <div class="bar"><span style:width={memPct + '%'}></span></div>
      <div class="between"><span class="row"><HardDrive size={16}/>Host disk</span>
        {disk ? formatBytes(disk.host_free_bytes) + ' free' : '—'}</div>
      <div class="bar"><span style:width={disk?.host_total_bytes ? (1 - disk.host_free_bytes / disk.host_total_bytes) * 100 + '%' : '0%'}></span></div>
    </div>
  </section>
  <section>
    <h3>Container details</h3>
    <dl class="card">
      <dt>Graphics</dt><dd>{status?.gpu_mode ?? '—'}</dd>
      <dt>Image size</dt><dd>{disk ? formatBytes(disk.docker_image_bytes) : '—'}</dd>
      <dt>Home volume</dt><dd>{disk ? formatBytes(disk.home_volume_bytes) : '—'}</dd>
      <dt>Commits</dt><dd>{status?.commit_count ?? '—'}</dd>
      <dt>Snapshots</dt><dd>{status?.snapshot_count ?? '—'}</dd>
    </dl>
  </section>
</div>
<div class="between">
  <button disabled={busy || !status?.container_exists} onclick={() => runAction('update')}><ArrowUpCircle size={16}/>Update packages</button>
  <details>
    <summary>Maintenance</summary>
    <button class="danger" disabled={busy || !cfg || !status?.container_exists} onclick={() => purge.showModal()}>
      <Trash2 size={16}/>Delete container and home
    </button>
  </details>
</div>
<dialog bind:this={purge} aria-labelledby="delete-title" onclose={() => confirmText = ''}>
  <h3 id="delete-title">Delete container and home?</h3>
  <p>This permanently deletes the container and everything in <code>/home/dev</code>.</p>
  <label>Type <strong>{cfg?.home_volume}</strong> to confirm
    <input bind:value={confirmText} autocomplete="off" />
  </label>
  {#if error}<p role="alert">{error}</p>{/if}
  <div class="row">
    <button onclick={() => purge.close()}>Cancel</button>
    <button class="danger" disabled={busy || !cfg?.home_volume || confirmText.trim() !== cfg.home_volume}
      onclick={destroyWithPurge}>Delete permanently</button>
  </div>
</dialog>

<style>
  header { margin-bottom: 20px; }
  .overview, .columns { display: grid; grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr); }
  .overview { background: var(--panel); border: 1px solid var(--border); border-radius: 12px; overflow: hidden; margin-bottom: 28px; }
  .identity { padding: 24px; align-self: center; overflow-wrap: anywhere; }
  .identity h3 { font-size: 24px; margin: 0; }
  .identity p { margin: 4px 0 24px; }
  .state { display: inline-flex; gap: 8px; align-items: center; color: var(--muted); font-size: 13px; margin-left: 4px; text-transform: capitalize; }
  .state::before { content: ''; width: 8px; height: 8px; background: currentColor; border-radius: 50%; }
  .running { color: #69dcbb; }
  .preview { position: relative; min-height: clamp(176px, 19vw, 300px); border: none; border-radius: 0; }
  .preview:focus-visible { outline-offset: -4px; }
  .preview img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; }
  .preview span { position: absolute; bottom: 12px; left: 16px; padding: 4px 8px; border-radius: 4px; background: #081628df; }
  .columns { gap: 20px; font-variant-numeric: tabular-nums; margin-bottom: 8px; }
  .columns section { display: flex; flex-direction: column; }
  .columns .card { flex: 1; padding: 20px; }
  .bar { height: 6px; background: var(--border); border: none; margin: 8px 0 20px; }
  .bar:last-child { margin-bottom: 0; }
  dl { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; margin-top: 0; }
  dt, summary, .card .row { color: var(--muted); }
  dd { margin: 0; text-align: right; }
  summary { cursor: pointer; padding: 8px; text-align: right; }
  dialog { background: var(--panel); padding: 24px; border: 1px solid var(--border); border-radius: 12px; max-width: 440px; }
  dialog::backdrop { background: #020910bf; }
  dialog input { display: block; width: 100%; margin: 8px 0 20px; }
  @media (max-width: 1050px) { .identity { padding: 16px; } .identity button { padding-inline: 8px; } }
  @media (max-height: 600px) {
    header { margin-bottom: 12px; }
    .overview { margin-bottom: 16px; }
    .preview { min-height: 152px; }
    .columns .card { padding: 16px; }
    .columns { margin-bottom: 0; }
  }
</style>
