<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type ContainerApp } from '../lib/api';

  let apps = $state<ContainerApp[]>([]);
  let filter = $state('');
  let loading = $state(false);
  let error = $state('');

  async function refresh() {
    loading = true;
    error = '';
    try {
      apps = await api.listApps();
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  async function launch(app: ContainerApp) {
    error = '';
    try {
      await api.launchApp(app.app_id, app.prime);
    } catch (e) {
      error = String(e);
    }
  }

  async function toggleExport(app: ContainerApp) {
    error = '';
    try {
      await api.toggleAppExport(app.app_id, !app.exported);
      await refresh();
    } catch (e) {
      error = String(e);
    }
  }

  async function togglePrime(app: ContainerApp) {
    error = '';
    try {
      await api.toggleAppPrime(app.app_id, !app.prime);
      await refresh();
    } catch (e) {
      error = String(e);
    }
  }

  const filtered = $derived(
    apps.filter(
      (a) =>
        a.entry.name.toLowerCase().includes(filter.toLowerCase()) ||
        a.app_id.toLowerCase().includes(filter.toLowerCase()),
    ),
  );

  onMount(refresh);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Applications</h2>
  <div class="row">
    <input bind:value={filter} placeholder="Filter apps..." />
    <button onclick={refresh} disabled={loading}>Refresh</button>
  </div>
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}

<div class="grid-3">
  {#each filtered as app (app.app_id)}
    <div class="card" style="margin-bottom: 0;">
      <div class="between" style="margin-bottom: 6px;">
        <strong>{app.entry.name}</strong>
        {#if app.exported}
          <span class="badge pass">Exported</span>
        {/if}
      </div>
      <div class="muted mono" style="margin-bottom: 10px;">{app.app_id}</div>
      <div class="row">
        <button class="primary" onclick={() => launch(app)}>Launch</button>
        <button onclick={() => toggleExport(app)}>
          {app.exported ? 'Unexport' : 'Export'}
        </button>
        <button onclick={() => togglePrime(app)}>
          {app.prime ? 'Prime: ON' : 'Prime: OFF'}
        </button>
      </div>
    </div>
  {/each}
</div>
