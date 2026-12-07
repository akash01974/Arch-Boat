<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';

  let lines = $state<string[]>([]);
  let error = $state('');

  async function refresh() {
    error = '';
    try {
      lines = await api.getLogs(120);
    } catch (e) {
      error = String(e);
    }
  }

  onMount(refresh);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Logs</h2>
  <button onclick={refresh}>Refresh</button>
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}

<pre class="code-box" style="max-height: 75vh;">{lines.length ? lines.join('\n') : 'No log entries yet.'}</pre>
