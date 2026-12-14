<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type DoctorReport, type LifecycleStatus } from '../lib/api';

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

  async function refresh() {
    loading = true;
    error = '';
    try {
      const [r, s] = await Promise.all([api.getDoctorReport(), api.getStatus()]);
      report = r;
      status = s;
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  async function createContainer() {
    creating = true;
    error = '';
    output = 'Creating ArchBoat container (this may take a few minutes on first build)...';
    try {
      output = await api.lifecycleAction('create');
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
  <div class="between">
    <div>
      <strong>Container Status:</strong>
      <span class="muted">{status?.container_exists ? status.container_status : 'Not created'}</span>
    </div>
    <button
      class="primary"
      disabled={creating || (report?.has_failures ?? true) || (status?.container_exists ?? false)}
      onclick={createContainer}
    >
      {creating ? 'Creating...' : status?.container_exists ? 'Already Created' : 'Create ArchBoat Container'}
    </button>
  </div>
  {#if output}
    <pre class="code-box" style="margin-top: 10px;">{output}</pre>
  {/if}
</div>
