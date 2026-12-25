<script lang="ts">
  import { onMount } from 'svelte';
  import { Copy, Plus, RefreshCw, ShieldCheck } from '@lucide/svelte';
  import { api, type DoctorReport, type HostResources, type LifecycleStatus, type OperatingMode, type SetupProgress } from '../lib/api';

  interface Props {
    onCreated?: () => void;
    onDone: () => void;
  }
  let { onCreated, onDone }: Props = $props();

  let report = $state<DoctorReport | null>(null);
  let status = $state<LifecycleStatus | null>(null);
  let host = $state<HostResources>({ total_ram_gb: 16, cpu_cores: 8 });
  let loading = $state(false);
  let creating = $state(false);
  let createdMessage = $state('');
  let error = $state('');
  let output = $state('');
  let progress = $state<SetupProgress | null>(null);

  // first-run options
  let memoryGb = $state<number>(10);
  let cpus = $state<number | null>(null);
  let mode = $state<OperatingMode>('normal');
  let restorePackages = $state(false);

  function parseGb(raw: string): number {
    const m = raw.trim().match(/^(\d+(?:\.\d+)?)\s*([gG][bB]?)?$/);
    if (m) {
      const n = Number(m[1]);
      if (Number.isFinite(n) && n >= 1) return Math.round(n * 2) / 2;
    }
    return 10;
  }

  async function refresh() {
    loading = true;
    error = '';
    try {
      const [r, s, cfg, h] = await Promise.all([
        api.getDoctorReport(),
        api.getStatus(),
        api.getConfig().catch(() => null),
        api.getHostResources().catch(() => ({ total_ram_gb: 16, cpu_cores: 8 })),
      ]);
      report = r;
      status = s;
      host = h;
      if (cfg) {
        memoryGb = parseGb(cfg.memory_limit || '10g');
        cpus = cfg.cpus ?? null;
        mode = cfg.mode ?? 'normal';
      }
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  async function createContainer() {
    creating = true;
    createdMessage = '';
    error = '';
    output = '';
    progress = { phase: 'starting', message: 'Starting setup...', percent: 2 };
    const clampedGb = Math.min(Math.max(Number(memoryGb) || 10, 1), Math.max(host.total_ram_gb, 64));
    const memLimit = `${Math.round(clampedGb * 2) / 2}g`;
    try {
      output = await api.setupCreate(memLimit, cpus, mode, restorePackages, (p) => {
        progress = p;
      });
      progress = { phase: 'done', message: output || 'Container is ready.', percent: 100 };
      createdMessage = output || 'Container created and running.';
      await refresh();
      onCreated?.();
    } catch (e) {
      error = String(e);
      progress = null;
    } finally {
      creating = false;
    }
  }

  let copyNotice = $state('');

  async function copyText(text: string) {
    try {
      await api.writeHostClipboard(text);
      copyNotice = 'Copied fix command to clipboard.';
    } catch {
      try {
        await navigator.clipboard?.writeText(text);
        copyNotice = 'Copied fix command to clipboard.';
      } catch {
        copyNotice = 'Unable to copy automatically; select and copy the command manually.';
      }
    }
    setTimeout(() => { copyNotice = ''; }, 2400);
  }

  onMount(refresh);

  const blockingFails = $derived(
    (report?.checks ?? []).filter((c) => c.status === 'fail' && !(mode === 'isolated' && ['display', 'audio', 'gpu', 'graphical_session'].includes(c.id)))
  );
</script>

<div class="page-head">
  <div class="between">
    <div class="title-group">
      <h2>Setup &amp; Environment Check</h2>
      {#if report}<span class="muted count">{report.checks.length} checks</span>{/if}
    </div>
    <div class="row toolbar">
      <button onclick={refresh} disabled={loading || creating} aria-busy={loading}>
        <RefreshCw size={15} aria-hidden="true" /> Re-run Doctor
      </button>
    </div>
  </div>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a security sandbox; membership in the host
  <code>docker</code> group is equivalent to <code>root</code> on the host.
</div>

{#if error}
  <div class="error-banner" role="alert">{error}</div>
{/if}
{#if copyNotice}
  <div class="card" role="status">{copyNotice}</div>
{/if}

<section class="section" aria-labelledby="firstrun-heading">
  <div class="section-head">
    <h3 id="firstrun-heading">Create ArchBoat Container</h3>
    <span class="muted count">
      {status?.container_exists ? status.container_status : 'Not created'}
    </span>
  </div>
  <div class="card firstrun-card">
    <div class="rows">
      <label class="row-item" for="setup-memory">
        <span class="row-text">
          <strong>RAM Allocation</strong>
          <span class="muted">Memory allocated to the container · Host: {host.total_ram_gb} GB</span>
        </span>
        <span class="row-control">
          <div class="unit-field">
            <input
              id="setup-memory"
              type="number"
              class="unit-input"
              min="1"
              max={Math.max(host.total_ram_gb, 64)}
              step="1"
              bind:value={memoryGb}
              disabled={creating || (status?.container_exists ?? false)}
            />
            <span class="unit-label">GB</span>
          </div>
        </span>
      </label>

      <label class="row-item" for="setup-cpus">
        <span class="row-text">
          <strong>CPU Cores</strong>
          <span class="muted">Empty uses all {host.cpu_cores} host threads</span>
        </span>
        <span class="row-control">
          <div class="unit-field">
            <input
              type="number"
              id="setup-cpus"
              class="unit-input"
              min="0.5"
              max={Math.max(host.cpu_cores, 64)}
              step="0.5"
              placeholder="Auto"
              value={cpus ?? ''}
              oninput={(e) => { const v = e.currentTarget.value; cpus = v === '' ? null : Number(v); }}
              disabled={creating || (status?.container_exists ?? false)}
            />
            <span class="unit-label">Cores</span>
          </div>
        </span>
      </label>

      <label class="row-item" for="setup-mode">
        <span class="row-text">
          <strong>Mode</strong>
          <span class="muted">Normal keeps host access; isolated drops audio, GPU and displays</span>
        </span>
        <span class="row-control">
          <select id="setup-mode" bind:value={mode} disabled={creating || (status?.container_exists ?? false)}>
            <option value="normal">Normal</option>
            <option value="isolated">Isolated (writable, proxy-only, no host audio/GPU/Wayland/X11)</option>
            <option value="hardened">Hardened</option>
          </select>
        </span>
      </label>

      <label class="row-item" for="setup-restore">
        <span class="row-text">
          <strong>Restore saved packages &amp; desktop</strong>
          <span class="muted">Runs <code>pacman -Syu</code> during setup (slower, requires fast Arch mirrors). Leave off for instant creation.</span>
        </span>
        <span class="row-control">
          <input
            id="setup-restore"
            type="checkbox"
            bind:checked={restorePackages}
            disabled={creating || (status?.container_exists ?? false)}
          />
        </span>
      </label>
    </div>

    {#if mode === 'isolated'}
      <div class="muted isolated-hint">
        Isolated mode uses proxy-only network and no host display, audio or GPU passthrough. Display and audio doctor failures will not block setup.
      </div>
    {/if}

    <div class="between create-row">
      <div class="row">
        <strong>Container Status:</strong>
        <span class="muted">{status?.container_exists ? status.container_status : 'Not created'}</span>
        {#if blockingFails.length > 0}
          <span class="badge fail">{blockingFails.length} blocking check(s)</span>
        {/if}
      </div>
      <button
        class="primary"
        disabled={creating || blockingFails.length > 0 || (status?.container_exists ?? false)}
        onclick={createContainer}
      >
        <Plus size={15} aria-hidden="true" />
        {creating ? 'Creating...' : status?.container_exists ? 'Already Created' : 'Create ArchBoat Container'}
      </button>
    </div>

    {#if creating || progress}
      <div class="progress">
        <div class="between progress-head">
          <span class="muted">{progress?.message ?? 'Working...'}</span>
          <span class="mono muted">{progress?.percent ?? 0}%</span>
        </div>
        <div
          class="progress-track"
          role="progressbar"
          aria-label="Container setup progress"
          aria-valuenow={progress?.percent ?? 0}
          aria-valuemin={0}
          aria-valuemax={100}
        >
          <span class="progress-fill" style={`width: ${progress?.percent ?? 0}%;`}></span>
        </div>
        <div class="muted progress-phase">Phase: <span class="mono">{progress?.phase ?? '...'}</span></div>
      </div>
    {/if}

    {#if createdMessage}
      <div class="card confirm-banner between" role="status">
        <div>
          <strong>{createdMessage}</strong>
          <div class="muted">Your container is running and ready to use.</div>
        </div>
        <button class="primary" onclick={onDone}>Open Dashboard &rarr;</button>
      </div>
    {:else if output}
      <pre class="code-box output-box">{output}</pre>
    {/if}
  </div>
</section>

{#if report}
  <section class="section" aria-labelledby="checks-heading">
    <div class="section-head">
      <h3 id="checks-heading">Environment Checks</h3>
    </div>
    <div class="grid-2">
      {#each report.checks as check (check.id)}
        <div class="card check-card">
          <div class="between check-head">
            <strong>{check.name}</strong>
            <span
              class="badge"
              class:pass={check.status === 'pass'}
              class:warn={check.status === 'warn'}
              class:fail={check.status === 'fail'}
            >
              {check.status === 'not_applicable' ? 'N/A' : check.status.toUpperCase()}
            </span>
          </div>
          <div class="check-summary">{check.summary}</div>
          {#each check.details as d}
            <div class="muted mono check-detail">{d}</div>
          {/each}
          {#if check.fix}
            <div class="row fix-row">
              <code class="mono fix-code">{check.fix}</code>
              <button aria-label={`Copy fix for ${check.name}`} onclick={() => copyText(check.fix!)}>
                <Copy size={14} aria-hidden="true" /> Copy
              </button>
            </div>
          {/if}
        </div>
      {/each}
    </div>
  </section>
{/if}

{#if !report && !error}
  <div class="muted empty-state">
    <ShieldCheck size={16} aria-hidden="true" /> Waiting for the environment report…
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

  .check-card {
    margin-bottom: 0;
  }

  .check-head {
    gap: 8px;
    margin-bottom: 8px;
  }

  .check-summary {
    margin-bottom: 8px;
    font-size: 13px;
  }

  .check-detail {
    margin-top: 2px;
  }

  .fix-row {
    margin-top: 12px;
    flex-wrap: nowrap;
  }

  .fix-row :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .fix-code {
    flex: 1;
    min-width: 0;
    overflow: auto;
    white-space: nowrap;
  }

  .firstrun-card {
    margin-bottom: 0;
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

  .row-control :global(select) {
    width: 100%;
  }

  .unit-field {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .unit-input {
    width: 72px;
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

  .isolated-hint {
    margin-top: 12px;
    font-size: 12px;
  }

  .create-row {
    margin-top: 16px;
    padding-top: 16px;
    border-top: 1px solid var(--border);
    flex-wrap: wrap;
  }

  .create-row :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .progress {
    margin-top: 16px;
  }

  .progress-head {
    margin-bottom: 8px;
  }

  .progress-track {
    height: 10px;
    border-radius: 999px;
    background: var(--bg);
    border: 1px solid var(--border);
    overflow: hidden;
  }

  .progress-fill {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 180ms ease;
  }

  .progress-phase {
    margin-top: 8px;
    font-size: 12px;
  }

  .output-box {
    margin-top: 16px;
  }

  .confirm-banner {
    margin: 16px 0 0;
    border-color: rgba(46, 160, 67, 0.55);
    background: rgba(46, 160, 67, 0.12);
  }

  .empty-state {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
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

    .create-row {
      align-items: flex-start;
      flex-direction: column;
      gap: 12px;
    }
  }
</style>
