<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type DoctorReport, type LifecycleStatus, type OperatingMode, type SetupProgress } from '../lib/api';

  interface Props {
    onDone: () => void;
  }
  let { onDone }: Props = $props();

  let report = $state<DoctorReport | null>(null);
  let status = $state<LifecycleStatus | null>(null);
  let loading = $state(false);
  let creating = $state(false);
  let error = $state('');
  let output = $state('');
  let progress = $state<SetupProgress | null>(null);

  // first-run options
  let memoryLimit = $state('10g');
  let cpus = $state<number | null>(null);
  let mode = $state<OperatingMode>('normal');

  async function refresh() {
    loading = true;
    error = '';
    try {
      const [r, s, cfg] = await Promise.all([api.getDoctorReport(), api.getStatus(), api.getConfig().catch(() => null)]);
      report = r;
      status = s;
      if (cfg) {
        memoryLimit = cfg.memory_limit || memoryLimit;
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
    error = '';
    output = '';
    progress = { phase: 'starting', message: 'Starting setup...', percent: 2 };
    try {
      output = await api.setupCreate(memoryLimit.trim() || '10g', cpus, mode, (p) => {
        progress = p;
      });
      await refresh();
      onDone();
    } catch (e) {
      error = String(e);
    } finally {
      creating = false;
    }
  }

  function copyText(text: string) {
    navigator.clipboard?.writeText(text);
  }

  onMount(refresh);

  const blockingFails = $derived(
    (report?.checks ?? []).filter((c) => c.status === 'Fail' && !(mode === 'isolated' && ['display', 'audio', 'gpu', 'graphical_session'].includes(c.id)))
  );
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Setup & Environment Check</h2>
  <button onclick={refresh} disabled={loading || creating}>Re-run Doctor</button>
</div>

<div class="notice">
  <strong>Security Notice:</strong> ArchBoat is not a security sandbox; membership in the host
  <code>docker</code> group is equivalent to <code>root</code> on the host.
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}

{#if report}
  <div class="grid-2">
    {#each report.checks as check (check.id)}
      <div class="card" style="margin-bottom: 0;">
        <div class="between" style="margin-bottom: 6px;">
          <strong>{check.name}</strong>
          <span
            class="badge"
            class:pass={check.status === 'Pass'}
            class:warn={check.status === 'Warn'}
            class:fail={check.status === 'Fail'}
          >
            {check.status === 'NotApplicable' ? 'N/A' : check.status.toUpperCase()}
          </span>
        </div>
        <div style="margin-bottom: 6px;">{check.summary}</div>
        {#each check.details as d}
          <div class="muted mono" style="margin-top: 2px;">{d}</div>
        {/each}
        {#if check.fix}
          <div class="row" style="margin-top: 8px;">
            <code class="mono" style="flex: 1;">{check.fix}</code>
            <button onclick={() => copyText(check.fix!)}>Copy</button>
          </div>
        {/if}
      </div>
    {/each}
  </div>
{/if}

<div class="card" style="margin-top: 16px;">
  <h3 style="margin-top: 0;">First-run configuration</h3>
  <div class="grid-3" style="margin-bottom: 12px;">
    <label>
      <div class="muted">Memory limit</div>
      <input bind:value={memoryLimit} placeholder="10g" style="width: 100%;" disabled={creating || (status?.container_exists ?? false)} />
    </label>
    <label>
      <div class="muted">CPU limit (cores, empty = host)</div>
      <input type="number" min="0.5" max="64" step="0.5" value={cpus ?? ''} oninput={(e) => { const v = e.currentTarget.value; cpus = v === '' ? null : Number(v); }} style="width: 100%;" disabled={creating || (status?.container_exists ?? false)} />
    </label>
    <label>
      <div class="muted">Mode</div>
      <select bind:value={mode} style="width: 100%;" disabled={creating || (status?.container_exists ?? false)}>
        <option value="normal">Normal</option>
        <option value="isolated">Isolated (writable, proxy-only, no host audio/GPU/Wayland/X11)</option>
        <option value="hardened">Hardened</option>
      </select>
    </label>
  </div>
  {#if mode === 'isolated'}
    <div class="muted" style="margin-bottom: 10px;">Isolated mode uses proxy-only network and no host display/audio/GPU passthrough. Display/audio doctor failures won't block setup.</div>
  {/if}

  <div class="between">
    <div>
      <strong>Container Status:</strong>
      <span class="muted">{status?.container_exists ? status.container_status : 'Not created'}</span>
      {#if blockingFails.length > 0}
        <span class="badge fail" style="margin-left: 8px;">{blockingFails.length} blocking check(s)</span>
      {/if}
    </div>
    <button
      class="primary"
      disabled={creating || blockingFails.length > 0 || (status?.container_exists ?? false)}
      onclick={createContainer}
    >
      {creating ? 'Creating...' : status?.container_exists ? 'Already Created' : 'Create ArchBoat Container'}
    </button>
  </div>

  {#if creating || progress}
    <div style="margin-top: 12px;">
      <div class="between" style="margin-bottom: 6px;">
        <span class="muted">{progress?.message ?? 'Working...'}</span>
        <span class="mono muted">{progress?.percent ?? 0}%</span>
      </div>
      <div style="background: var(--surface-2); border: 1px solid var(--border); border-radius: 999px; height: 10px; overflow: hidden;">
        <div style={`height: 100%; width: ${progress?.percent ?? 0}%; background: var(--accent); transition: width 180ms ease;`}></div>
      </div>
      <div class="muted" style="margin-top: 6px;">Phase: <span class="mono">{progress?.phase ?? '...'}</span></div>
    </div>
  {/if}

  {#if output}
    <pre class="code-box" style="margin-top: 10px;">{output}</pre>
  {/if}
</div>
