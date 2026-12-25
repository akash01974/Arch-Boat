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

  import { LayoutDashboard, Monitor, Shield, LayoutGrid, Package, ScrollText, Settings, Stethoscope } from '@lucide/svelte';

  const pages = [
    ['dashboard', 'Dashboard', LayoutDashboard],
    ['desktop', 'Desktop', Monitor],
    ['sandbox', 'Sandbox', Shield],
    ['apps', 'Applications', LayoutGrid],
    ['packages', 'Packages', Package],
    ['logs', 'Logs', ScrollText],
    ['settings', 'Settings', Settings],
    ['setup', 'Setup / Doctor', Stethoscope],
  ] as const;
  type Tab = (typeof pages)[number][0];
  let tab = $state<Tab>('dashboard');
  let desktopFullscreen = $state(false);
  let containerName = $state('archboat');
  let containerRunning = $state(false);
  let containerExists = $state(false);
  let containerMode = $state<'normal' | 'isolated' | 'hardened'>('normal');

  async function refreshSidebarStatus() {
    try {
      const [status, cfg] = await Promise.all([
        api.getStatus(),
        api.getConfig().catch(() => null),
      ]);
      containerExists = status.container_exists;
      containerRunning = status.container_running;
      if (cfg) {
        containerName = cfg.container_name;
        containerMode = cfg.mode;
      }
      return status;
    } catch {
      return null;
    }
  }

  onMount(async () => {
    try {
      const [status, initialTab] = await Promise.all([
        refreshSidebarStatus(),
        api.desktopInitialTab().catch(() => 'dashboard' as const),
      ]);
      if (!status || !status.container_exists) {
        tab = 'setup';
      } else if (initialTab === 'desktop') {
        // An unavailable host audio socket need not block the private viewer.
        tab = 'desktop';
      } else {
        const doc = await api.getDoctorReport();
        const blocking = doc.checks.some(
          (c) =>
            c.status === 'fail' &&
            !(containerMode === 'isolated' && ['display', 'audio', 'gpu', 'graphical_session'].includes(c.id)),
        );
        if (blocking && tab === 'dashboard') {
          tab = 'setup';
        }
      }
    } catch {
      tab = 'setup';
    }
  });
</script>

<div class="layout" class:viewer={tab === 'desktop' && !desktopFullscreen} class:fullscreen-host={desktopFullscreen && tab === 'desktop'}>
  {#if !(desktopFullscreen && tab === 'desktop')}
    <a class="skip" href="#content">Skip to content</a>
    <nav class="sidebar" aria-label="Primary">
      <div class="brand">
        <img width="36" height="36" src="/archboat.svg" alt="" />
        <div class="brand-meta">
          <h1>ArchBoat</h1>
          <span class="brand-status">
            <span class="status-dot" class:live={containerRunning} class:stopped={containerExists && !containerRunning}></span>
            {containerName}
          </span>
        </div>
      </div>
      {#each pages as [id, name, Icon]}
        <button class="nav-btn" class:active={tab === id} class:bottom={id === 'settings'}
          aria-current={tab === id ? 'page' : undefined} aria-label={name} title={name}
          onclick={() => (tab = id)}>
          <Icon size={18} /><span>{name}</span>
        </button>
      {/each}
      <div class="sidebar-footer">ArchBoat v0.1.0</div>
    </nav>
  {/if}

  <main id="content" tabindex="-1"
    class="main"
    class:desktop-tab={tab === 'desktop' && !desktopFullscreen}
    class:desktop-fullscreen={tab === 'desktop' && desktopFullscreen}
  >
    {#if tab === 'setup'}
      <SetupWizard
        onCreated={() => { void refreshSidebarStatus(); }}
        onDone={() => { void refreshSidebarStatus(); tab = 'dashboard'; }}
      />
    {:else if tab === 'dashboard'}
      <Dashboard
        openDesktop={() => (tab = 'desktop')}
        openSetup={() => (tab = 'setup')}
        onStatusChange={() => { void refreshSidebarStatus(); }}
      />
    {:else if tab === 'desktop'}
      <DesktopView onFullscreenChange={(fs) => (desktopFullscreen = fs)} openSetup={() => (tab = 'setup')} />
    {:else if tab === 'sandbox'}
      <SandboxView />
    {:else if tab === 'apps'}
      <AppsGrid />
    {:else if tab === 'packages'}
      <PackagesView />
    {:else if tab === 'logs'}
      <LogsView />
    {:else if tab === 'settings'}
      <SettingsView openSetup={() => (tab = 'setup')} />
    {/if}
  </main>
</div>
