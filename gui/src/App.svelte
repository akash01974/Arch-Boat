<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import SetupWizard from './components/SetupWizard.svelte';
  import Dashboard from './components/Dashboard.svelte';
  import AppsGrid from './components/AppsGrid.svelte';
  import PackagesView from './components/PackagesView.svelte';
  import LogsView from './components/LogsView.svelte';
  import SettingsView from './components/SettingsView.svelte';

  type Tab = 'dashboard' | 'apps' | 'packages' | 'logs' | 'settings' | 'setup';
  let tab = $state<Tab>('dashboard');

  onMount(async () => {
    try {
      const [status, doctor] = await Promise.all([api.getStatus(), api.getDoctorReport()]);
      if (!status.container_exists || doctor.has_failures) {
        tab = 'setup';
      }
    } catch {
      tab = 'setup';
    }
  });
</script>

<div class="layout">
  <aside class="sidebar">
    <div class="brand">
      <h1>ArchBoat</h1>
      <span>Arch Linux Container</span>
    </div>
    <button class="nav-btn" class:active={tab === 'dashboard'} onclick={() => (tab = 'dashboard')}>
      Dashboard
    </button>
    <button class="nav-btn" class:active={tab === 'apps'} onclick={() => (tab = 'apps')}>
      Applications
    </button>
    <button class="nav-btn" class:active={tab === 'packages'} onclick={() => (tab = 'packages')}>
      Packages
    </button>
    <button class="nav-btn" class:active={tab === 'logs'} onclick={() => (tab = 'logs')}>
      Logs
    </button>
    <button class="nav-btn" class:active={tab === 'settings'} onclick={() => (tab = 'settings')}>
      Settings
    </button>
    <button class="nav-btn" class:active={tab === 'setup'} onclick={() => (tab = 'setup')}>
      Setup / Doctor
    </button>
  </aside>

  <main class="main">
    {#if tab === 'setup'}
      <SetupWizard onDone={() => (tab = 'dashboard')} />
    {:else if tab === 'dashboard'}
      <Dashboard />
    {:else if tab === 'apps'}
      <AppsGrid />
    {:else if tab === 'packages'}
      <PackagesView />
    {:else if tab === 'logs'}
      <LogsView />
    {:else if tab === 'settings'}
      <SettingsView />
    {/if}
  </main>
</div>
