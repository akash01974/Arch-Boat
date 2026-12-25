<script lang="ts">
  import { onMount } from 'svelte';
  import { RefreshCw } from '@lucide/svelte';
  import { api } from '../lib/api';

  let lines = $state<string[]>([]);
  let loading = $state(true);
  let error = $state('');

  async function refresh() {
    loading = true;
    error = '';
    try {
      lines = await api.getLogs(120);
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  onMount(refresh);
</script>

<div class="page-head between">
  <div class="title-group">
    <h2>Logs</h2>
    <span class="muted count">{lines.length} {lines.length === 1 ? 'line' : 'lines'}</span>
  </div>
  <button onclick={refresh} disabled={loading} aria-busy={loading}>
    <RefreshCw size={15} aria-hidden="true" /> {loading ? 'Loading…' : 'Refresh'}
  </button>
</div>

{#if error}
  <div class="error-banner" role="alert">{error}</div>
{/if}

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<pre class="code-box logs" role="region" aria-label="Container logs" tabindex="0">{loading && lines.length === 0 ? 'Loading logs…' : lines.length ? lines.join('\n') : 'No log entries yet.'}</pre>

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

  .page-head :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .logs {
    min-height: 240px;
    max-height: calc(100vh - 160px);
    margin: 0;
    background: var(--bg);
    line-height: 1.6;
    tab-size: 4;
  }

  @media (max-width: 820px) {
    .logs {
      min-height: 200px;
      max-height: calc(100vh - 132px);
    }
  }
</style>
