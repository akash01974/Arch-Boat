<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import SetupWizard from './components/SetupWizard.svelte';
  import Dashboard from './components/Dashboard.svelte';
  import AppsGrid from './components/AppsGrid.svelte';
  import PackagesView from './components/PackagesView.svelte';
  import LogsView from './components/LogsView.svelte';
  import SettingsView from './components/SettingsView.svelte';
  import SandboxView from './components/SandboxView.svelte';
  import DesktopView from './components/DesktopView.svelte';

  type Tab =
    | 'dashboard'
    | 'desktop'
    | 'sandbox'
    | 'apps'
    | 'packages'
    | 'logs'
    | 'settings'
    | 'setup';
  let tab = $state<Tab>('dashboard');
  let desktopFullscreen = $state(false);

  onMount(async () => {
    try {
      const [status, doctor, initialTab] = await Promise.all([
        api.getStatus(),
        api.getDoctorReport(),
        api.desktopInitialTab().catch(() => 'dashboard' as const),
      ]);
      if (!status.container_exists || doctor.has_failures) {
        tab = 'setup';
      } else if (initialTab === 'desktop') {
        tab = 'desktop';
      }
    } catch {
      tab = 'setup';
    }
  });
</script>

<div class="layout" class:fullscreen-host={desktopFullscreen && tab === 'desktop'}>
  {#if !(desktopFullscreen && tab === 'desktop')}
    <aside class="sidebar">
      <div class="brand">
        <h1>ArchBoat</h1>
        <span>Arch Linux Container</span>
      </div>
      <button class="nav-btn" class:active={tab === 'dashboard'} onclick={() => (tab = 'dashboard')}>
        Dashboard
      </button>
      <button class="nav-btn" class:active={tab === 'desktop'} onclick={() => (tab = 'desktop')}>
        Desktop
      </button>
      <button class="nav-btn" class:active={tab === 'sandbox'} onclick={() => (tab = 'sandbox')}>
        Sandbox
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
  {/if}

  <main
    class="main"
    class:desktop-tab={tab === 'desktop' && !desktopFullscreen}
    class:desktop-fullscreen={tab === 'desktop' && desktopFullscreen}
  >
    {#if tab === 'setup'}
      <SetupWizard onDone={() => (tab = 'dashboard')} />
    {:else if tab === 'dashboard'}
      <Dashboard />
    {:else if tab === 'desktop'}
      <DesktopView onFullscreenChange={(fs) => (desktopFullscreen = fs)} />
    {:else if tab === 'sandbox'}
      <SandboxView />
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
