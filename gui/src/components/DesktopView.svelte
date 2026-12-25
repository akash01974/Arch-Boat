<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { Maximize, Minimize, SlidersHorizontal, RefreshCw, Unplug, Keyboard, Clipboard, Lock, Unlock } from '@lucide/svelte';
  import { devicePixelRatio } from 'svelte/reactivity/window';
  import { matchResolution, pixelLayout } from '../lib/desktopPixels';
  import { RfbTransport } from '../lib/rfbTransport';
  import type RFB from '@novnc/novnc';
  import { loadRfb } from '../lib/loadRfb';
  import { api, type DesktopStatus } from '../lib/api';

  interface Props {
    onFullscreenChange?: (fullscreen: boolean) => void;
    openSetup?: () => void;
  }
  let { onFullscreenChange, openSetup }: Props = $props();

  const RESOLUTIONS = ['1280x720', '1280x800', '1366x768', '1600x900', '1920x1080', '1920x1200', '2560x1440', '2560x1600', '3840x2160'];

  let status = $state<DesktopStatus | null>(null);
  let wm = $state('xfce4');
  let renderNode = $state(false);
  let customPackages = $state('');
  let customCommand = $state('[]');
  let nativeSize = $state(false);
  let viewWidth = $state(0);
  let viewHeight = $state(0);
  let frameWidth = $state(0);
  let frameHeight = $state(0);
  let isolated = $state(false);
  let containerExists = $state(true);
  let needsRecreation = $state(false);
  const density = $derived(devicePixelRatio.current ?? 1);
  const layout = $derived(pixelLayout(viewWidth, viewHeight, frameWidth, frameHeight, density, nativeSize));
  const resolution = $derived(frameWidth && frameHeight ? frameWidth + 'x' + frameHeight : status?.resolution ?? '');
  const matching = $derived(matchResolution(viewWidth, viewHeight, density));
  const canConnect = $derived(status?.running ? status.socket_ready : status?.installed);
  const activeWm = $derived(status?.active_wm || wm);
  let canvasObserver: MutationObserver | undefined;
  let usePrime = $state(false);
  let busy = $state(false);
  let busyMessage = $state('');
  let connecting = $state(false);
  let connected = $state(false);
  let localCursor = $state(false);
  let preferLocalCursor = $state(true);
  let smooth = $state(false);
  let passthroughAvailable = $state(false);
  let passthroughActive = $state(false);
  let destroyed = false;
  let connectTimer: ReturnType<typeof setTimeout> | undefined;
  let desktopTitle = $state('');
  let isFullscreen = $state(false);
  let toolbarOpen = $state(false);
  let toolbarTimer: ReturnType<typeof setTimeout> | undefined;
  const overlay = $derived(isFullscreen && connected);

  async function syncPassthrough() {
    try {
      const st = await api.desktopPassthroughStatus();
      passthroughAvailable = st.available;
      passthroughActive = st.active;
    } catch {
      passthroughAvailable = false;
      passthroughActive = false;
    }
  }

  async function togglePassthrough() {
    const next = !passthroughActive;
    error = '';
    try {
      passthroughActive = await api.desktopSetPassthrough(next);
      if (passthroughActive) {
        if (overlay) hideToolbar();
        rfb?.focus();
      }
    } catch (e) {
      error = String(e);
    }
  }

  function revealToolbar() {
    clearTimeout(toolbarTimer);
    toolbarOpen = true;
    if (passthroughAvailable) void syncPassthrough();
  }

  function hideToolbar() {
    clearTimeout(toolbarTimer);
    toolbarOpen = false;
    showClipboard = false;
  }

  function scheduleHide() {
    clearTimeout(toolbarTimer);
    toolbarTimer = setTimeout(() => {
      if (!showClipboard && !toolbarEl?.matches(':hover') && !toolbarEl?.querySelector(':focus-visible')) hideToolbar();
    }, 650);
  }

  $effect(() => {
    if (!message) return;
    const timer = setTimeout(() => { message = ''; }, 2400);
    return () => clearTimeout(timer);
  });

  // noVNC only rescales on window resize; re-apply whenever our sized wrapper changes
  // (initial framebuffer negotiation, Fit <-> 1:1 toggle, or opening Controls/Clipboard).
  $effect(() => {
    const w = layout?.width;
    const h = layout?.height;
    if (!connected || !w || !h) return;
    void tick().then(() => {
      if (rfb && connected) rfb.scaleViewport = true;
    });
  });
  let inputCaptured = $state(false);
  let showDetails = $state(false);
  let error = $state('');
  let message = $state('');

  let showClipboard = $state(false);
  let shareText = $state(false);
  let clipboardNote = $state('');
  let lastShared = '';
  let clipboardVersion = 0;
  let clipboardReading = false;
  let clipboardSendText = $state('');
  let clipboardReceivedText = $state('');

  async function installSelected() {
    const cfg = await api.getConfig();
    cfg.desktop.wm = wm;
    cfg.desktop.render_node = wm === 'hyprland' && renderNode;
    if (wm === 'custom') {
      const argv = JSON.parse(customCommand);
      if (!Array.isArray(argv) || !argv.length || !argv.every(a => typeof a === 'string') || !argv[0] || argv[0].startsWith('-')) {
        throw new Error('Enter a JSON array with the executable and its arguments.');
      }
      cfg.desktop.custom_command = argv;
      cfg.desktop.custom_packages = customPackages.trim().split(/[,\s]+/).filter(Boolean);
    } else {
      cfg.desktop.custom_command = [];
      cfg.desktop.custom_packages = [];
    }
    await api.saveConfig(cfg);
    if ((await api.getStatus()).needs_reconciliation) {
      needsRecreation = true;
      throw new Error('Desktop selection saved. Click Recreate container to update mounts/device access, then install the desktop.');
    }
    await api.desktopInstall();
    if ((await api.getStatus()).needs_reconciliation) {
      needsRecreation = true;
      throw new Error('Desktop installed. Click Recreate container to mount the private display socket before connecting.');
    }
  }

  let screenEl: HTMLDivElement | null = null;
  let toolbarEl: HTMLDivElement | null = null;
  let rfb: RFB | null = null;
  let transport: RfbTransport | null = null;

  // Monotonic guard: a newer connect/disconnect invalidates in-flight connectDisplay runs.
  let connectSeq = 0;

  async function refreshStatus() {
    try {
      const [s, containerStatus] = await Promise.all([
        api.desktopStatus(),
        api.getStatus().catch(() => null),
      ]);
      status = s;
      if (containerStatus) {
        containerExists = containerStatus.container_exists;
        needsRecreation = containerStatus.needs_reconciliation;
      }
      return s;
    } catch (e) {
      error = String(e);
      return null;
    }
  }

  async function recreateContainer() {
    const cfg = await api.getConfig();
    try {
      await api.applyConfigAndRecreate(cfg, false, cfg.container_name);
    } catch (e) {
      const msg = String(e);
      if (msg.includes('SENSITIVE_FOLDERS|')) {
        throw new Error('Sensitive shared folders require confirmation in Settings → Apply & Recreate.');
      }
      throw e;
    }
    needsRecreation = false;
  }

  function resetClipboard() {
    clipboardVersion++;
    lastShared = clipboardSendText = clipboardReceivedText = clipboardNote = '';
    showClipboard = shareText = false;
  }

  function cleanupRfb() {
    clearTimeout(connectTimer);
    canvasObserver?.disconnect();
    canvasObserver = undefined;
    frameWidth = frameHeight = 0;
    resetClipboard();
    if (passthroughActive) {
      passthroughActive = false;
      void api.desktopSetPassthrough(false).catch(() => {});
    }
    localCursor = false;
    hideToolbar();
    const previous = rfb;
    rfb = null;
    if (previous) {
      try {
        previous.disconnect();
      } catch {
        // ignore disconnect errors during teardown
      }
    }
    if (transport) {
      transport.close();
      transport = null;
    }
    if (screenEl) {
      screenEl.replaceChildren();
    }
    connected = false;
    connecting = false;
    inputCaptured = false;
    desktopTitle = '';
  }

  // Observe the negotiated framebuffer, including resizes from a CLI or
  // another viewer. CSS size changes alone never trigger a guest resize.
  function observeFramebuffer(target: HTMLElement) {
    const readSize = () => {
      const canvas = target.querySelector('canvas');
      if (!canvas?.width || !canvas.height) return;
      frameWidth = canvas.width;
      frameHeight = canvas.height;
    };
    canvasObserver = new MutationObserver(readSize);
    canvasObserver.observe(target, { subtree: true, childList: true, attributeFilter: ['width', 'height'] });
    readSize();
  }

  function releaseInput() {
    if (rfb) {
      try {
        rfb.blur();
      } catch {
        // ignore
      }
    }
    if (document.activeElement instanceof HTMLElement) {
      document.activeElement.blur();
    }
    toolbarEl?.focus();
    inputCaptured = false;
  }

  async function connectDisplay() {
    if (!screenEl || destroyed) return;
    const seq = ++connectSeq;
    cleanupRfb();
    error = '';
    message = '';
    connecting = true;

    try {
      const s = await refreshStatus();
      if (seq !== connectSeq) return;
      if (!s) {
        connecting = false;
        return;
      }
      if (s.running && !s.socket_ready) {
        error = s.health_issue || 'Restart the desktop to reopen the private stream.';
        connecting = false;
        showDetails = true;
        return;
      }
      if (!s.installed && !s.running) {
        error = 'Desktop environment is not installed. Click Install Desktop first.';
        connecting = false;
        showDetails = true;
        return;
      }
      if (!s.running) {
        await api.desktopStart();
        if (seq !== connectSeq) return;
        await refreshStatus();
        if (seq !== connectSeq) return;
      }

      const { default: RFB } = await loadRfb();
      if (seq !== connectSeq || !screenEl) return;
      const bridge = api.desktopConnection(
        data => chan.pushBytes(data),
        reason => chan.fail(reason),
      );
      const chan = new RfbTransport(bridge.send, bridge.disconnect);
      chan.smooth = smooth;
      transport = chan;

      const client = new RFB(screenEl, chan, { shared: true });
      // Never show a second pointer ahead of a server-rendered cursor.
      client.showDotCursor = false;
      client.qualityLevel = smooth ? 7 : 9;
      // noVNC measures the sized wrapper and uses the same factor for input.
      client.scaleViewport = true;
      observeFramebuffer(screenEl);
      client.resizeSession = false;
      client.focusOnClick = true;
      client.background = '#0a0e12';

      client.addEventListener('connect', () => {
        if (client !== rfb) return;
        clearTimeout(connectTimer);
        connecting = false;
        connected = true;
        error = '';
        showDetails = false;
        if (status?.health_issue) showDetails = true;
      });

      client.addEventListener('disconnect', (ev: Event) => {
        if (client !== rfb) return;
        canvasObserver?.disconnect();
        canvasObserver = undefined;
        frameWidth = frameHeight = 0;
        clearTimeout(connectTimer);
        resetClipboard();
        hideToolbar();
        localCursor = false;
        const detail = (ev as CustomEvent<{ clean?: boolean }>).detail;
        connected = false;
        connecting = false;
        inputCaptured = false;
        desktopTitle = '';
        if (isFullscreen) void setNativeFullscreen(false);
        void refreshStatus();
        if (detail && detail.clean === false && !error) {
          error = 'Desktop connection closed unexpectedly.';
        }
      });

      client.addEventListener('desktopname', (ev: Event) => {
        if (client !== rfb) return;
        const detail = (ev as CustomEvent<{ name?: string }>).detail;
        desktopTitle = detail?.name ?? '';
      });

      client.addEventListener('clipboard', (ev: Event) => {
        const detail = (ev as CustomEvent<{ text?: string }>).detail;
        if (typeof detail?.text === 'string') {
          if (client !== rfb || !connected) return;
          clipboardVersion++;
          clipboardReceivedText = detail.text;
          if (shareText && document.hasFocus() && detail.text !== lastShared) {
            void copyReceivedClipboard();
          }
        }
      });

      rfb = client;
      connectTimer = setTimeout(() => {
        if (seq !== connectSeq || connected) return;
        error = 'Timed out waiting for the desktop stream. Check session health and reconnect.';
        connectSeq++;
        cleanupRfb();
      }, 15000);
      const useLocalCursor = await bridge.connect(preferLocalCursor);
      if (seq !== connectSeq) return;
      localCursor = useLocalCursor;
      chan.open();
    } catch (e) {
      if (seq === connectSeq) {
        error = String(e);
        cleanupRfb();
      }
    }
  }

  async function disconnectDisplay() {
    connectSeq++;
    cleanupRfb();
    if (isFullscreen) await setNativeFullscreen(false);
  }

  function changeQuality(adaptive: boolean) {
    smooth = adaptive;
    if (!transport || !rfb) return;
    transport.smooth = smooth;
    // noVNC renegotiates the encoding list on a public qualityLevel change.
    rfb.qualityLevel = smooth ? 7 : 9;
    if (!smooth) transport.refreshFrame(frameWidth, frameHeight);
  }

  async function reconnectDisplay() {
    await disconnectDisplay();
    await connectDisplay();
  }

  async function runDesktopAction(
    label: string,
    fn: () => Promise<void>,
    disconnectFirst = false,
    progressText = '',
  ) {
    busy = true;
    busyMessage = progressText || `${label}…`;
    error = '';
    message = '';
    try {
      if (disconnectFirst) {
        await disconnectDisplay();
      }
      await fn();
      message = label;
      await refreshStatus();
    } catch (e) {
      await refreshStatus();
      error = String(e);
      showDetails = true;
    } finally {
      busy = false;
      busyMessage = '';
    }
  }

  async function setResolution(value: string) {
    if (!value || busy) return;
    await runDesktopAction('Desktop resolution set to ' + value, async () => {
      await api.desktopSetResolution(value);
    });
  }

  async function matchViewer() {
    showDetails = showClipboard = false;
    await tick();
    const target = matchResolution(viewWidth, viewHeight, density);
    if (target) await setResolution(target);
  }

  async function togglePrime() {
    const next = !usePrime;
    await runDesktopAction('App PRIME ' + (next ? 'enabled' : 'disabled'), async () => {
      await api.desktopSetPrime(next);
      usePrime = next;
    });
  }

  function sendClipboard(text: string) {
    if (!rfb || !connected || !text) return;
    if (new TextEncoder().encode(text).length > 1048576) {
      clipboardNote = 'Text exceeds 1 MiB.';
      return;
    }
    rfb.clipboardPasteFrom(text);
    clipboardNote = 'Sent to desktop.';
  }

  async function sendHostClipboard(auto = false) {
    if (clipboardReading || !connected || (auto && !document.hasFocus())) return;
    clipboardReading = true;
    const version = clipboardVersion;
    try {
      const text = await api.readHostClipboard();
      if (version !== clipboardVersion || !connected || (auto && (!shareText || !document.hasFocus()))) return;
      if (!text) {
        if (!auto) clipboardNote = 'No text on the host clipboard.';
        lastShared = '';
      } else if (!auto || text !== lastShared) {
        lastShared = text;
        sendClipboard(text);
      }
    } catch (e) {
      if (version === clipboardVersion) clipboardNote = String(e);
    } finally {
      clipboardReading = false;
    }
  }

  async function copyReceivedClipboard() {
    if (!connected || !clipboardReceivedText) return;
    const version = clipboardVersion;
    lastShared = clipboardReceivedText;
    try {
      await api.writeHostClipboard(clipboardReceivedText);
      if (version === clipboardVersion) clipboardNote = 'Copied to host.';
    } catch (e) {
      if (version === clipboardVersion) clipboardNote = String(e);
    }
  }

  $effect(() => {
    if (!shareText || !connected) return;
    const sync = () => { void sendHostClipboard(true); };
    const timer = setInterval(sync, 900);
    window.addEventListener('focus', sync);
    sync();
    return () => {
      clearInterval(timer);
      window.removeEventListener('focus', sync);
      clipboardVersion++;
      lastShared = '';
    };
  });

  async function setNativeFullscreen(next: boolean) {
    try {
      const actual = await api.desktopSetFullscreen(next);
      hideToolbar();
      isFullscreen = actual;
      onFullscreenChange?.(actual);
    } catch (e) {
      error = `Fullscreen failed: ${String(e)}`;
    }
  }

  function toggleFullscreen() {
    void setNativeFullscreen(!isFullscreen);
  }

  function handleWindowKeydown(ev: KeyboardEvent) {
    if (ev.key === 'F8' && overlay) {
      ev.preventDefault();
      ev.stopPropagation();
      if (ev.repeat) return;
      if (toolbarOpen) {
        hideToolbar();
        rfb?.focus();
      } else {
        revealToolbar();
        releaseInput();
      }
      return;
    }
    if (ev.key === 'F11') {
      ev.preventDefault();
      ev.stopPropagation();
      toggleFullscreen();
      return;
    }
    if (ev.ctrlKey && ev.shiftKey && ev.key === 'Escape') {
      ev.preventDefault();
      ev.stopPropagation();
      if (passthroughActive) {
        passthroughActive = false;
        void api.desktopSetPassthrough(false).catch(() => {});
      }
      if (overlay) revealToolbar();
      releaseInput();
    }
  }

  function handleWindowFocus() {
    if (passthroughAvailable) void syncPassthrough();
  }

  onMount(async () => {
    window.addEventListener('keydown', handleWindowKeydown, { capture: true });
    window.addEventListener('focus', handleWindowFocus);
    void syncPassthrough();
    const fullscreen = await api.desktopIsFullscreen().catch(() => false);
    if (destroyed) return;
    isFullscreen = fullscreen;
    onFullscreenChange?.(isFullscreen);

    const { desktop, mode } = await api.getConfig();
    if (destroyed) return;
    wm = desktop.wm;
    isolated = mode === 'isolated';
    usePrime = desktop.use_prime;
    renderNode = desktop.render_node;
    customPackages = desktop.custom_packages.join(' ');
    customCommand = JSON.stringify(desktop.custom_command);
    const s = await refreshStatus();
    if (s?.running && s.socket_ready && s.healthy) {
      void connectDisplay();
    } else {
      showDetails = true;
    }
  });

  onDestroy(() => {
    destroyed = true;
    connectSeq++;
    clearTimeout(toolbarTimer);
    window.removeEventListener('keydown', handleWindowKeydown, { capture: true });
    window.removeEventListener('focus', handleWindowFocus);
    if (passthroughActive) {
      void api.desktopSetPassthrough(false).catch(() => {});
    }
    if (isFullscreen) {
      void api.desktopSetFullscreen(false).catch(() => {});
      onFullscreenChange?.(false);
    }
    cleanupRfb();
  });
</script>

<div class="desktop-root" class:fullscreen-mode={isFullscreen}>
  {#if overlay && !toolbarOpen}
    <button class="toolbar-handle" aria-label="Show desktop toolbar (F8)"
      aria-keyshortcuts="F8" title="Show desktop toolbar (F8)"
      onpointerenter={() => { revealToolbar(); scheduleHide(); }} onclick={() => { revealToolbar(); releaseInput(); }}>
    </button>
  {/if}
  <div role="group" aria-label="Desktop controls" class="tools" class:overlay class:concealed={overlay && !toolbarOpen}
    onpointerenter={() => overlay && revealToolbar()} onpointerleave={() => overlay && scheduleHide()}>
    <div bind:this={toolbarEl} class="desktop-toolbar" tabindex="-1">
      <div class="row" style="gap: 8px;">
        {#if connected}
          <span class="badge {status?.health_issue ? 'warn' : 'pass'}">{status?.health_issue ? 'Check desktop' : 'Connected'}</span>
        {:else if status?.running}
          <span class="badge warn">{status.healthy ? 'Running' : 'Needs attention'}</span>
        {:else if status?.installed}
          <span class="badge">Stopped</span>
        {:else}
          <span class="badge fail">Not installed</span>
        {/if}

        <span class="session-name" title={desktopTitle || status?.backend || wm}>
          {status?.active_wm ?? wm}
        </span>
      </div>

      <div class="row" style="gap: 8px;">
        <select aria-label="Guest resolution" title="Set the guest desktop resolution" value={resolution}
          onchange={e => { const value = e.currentTarget.value; e.currentTarget.value = resolution; void setResolution(value); }}
          disabled={busy || connecting || !status}>
          {#if !RESOLUTIONS.includes(resolution)}
            <option value={resolution}>{resolution.replace('x', '×') || 'Resolution'}</option>
          {/if}
          {#each RESOLUTIONS as res}
            <option value={res}>{res.replace('x', '×')}</option>
          {/each}
        </select>
        {#if connected}
          <select aria-label="Viewer zoom" title="Change the local view without resizing the desktop"
            value={nativeSize ? 'native' : 'fit'} onchange={e => nativeSize = e.currentTarget.value === 'native'}>
            <option value="fit">Fit · {layout?.percent ?? 100}%</option>
            <option value="native">1:1 pixels</option>
          </select>
          <button class="match-view" onclick={matchViewer}
            title={matching ? 'Set the guest to ' + matching + ' for one physical pixel per desktop pixel' : 'Viewer is outside the supported resolution range'}
            disabled={busy || !matching || matching === resolution}>Match viewer</button>
        {/if}

        {#if connected}
          {#if passthroughAvailable}
            <button
              class:primary={passthroughActive}
              aria-pressed={passthroughActive}
              onclick={togglePassthrough}
              title="Disable host Hyprland keybinds so all shortcuts go straight to ArchBoat (Super+Alt+P)"
            >
              {#if passthroughActive}<Lock size={15}/>{:else}<Unlock size={15}/>{/if}
              {passthroughActive ? 'Host keys off' : 'Pass keys'}
            </button>
          {/if}
          <button
            onclick={releaseInput}
            title="Release keyboard/mouse capture (Ctrl+Shift+Esc)"
          >
            <Keyboard size={16}/> Release input
          </button>
          <button aria-expanded={showClipboard} class:primary={shareText}
            onclick={() => { releaseInput(); showClipboard = !showClipboard; }}>
            <Clipboard size={16}/> Clipboard{shareText ? ' on' : ''}
          </button>
          <button onclick={reconnectDisplay} disabled={busy} title="Reconnect" aria-label="Reconnect"><RefreshCw size={16}/></button>
          <button onclick={disconnectDisplay} disabled={busy} title="Disconnect" aria-label="Disconnect"><Unplug size={16}/></button>
        {:else if connecting}
          <span role="status">Connecting…</span>
        {/if}

        <button
          class:primary={isFullscreen}
          onclick={toggleFullscreen}
          aria-label={isFullscreen ? "Exit fullscreen" : "Fullscreen"} title="Toggle fullscreen (F11)"
        >
          {#if isFullscreen}<Minimize size={16}/>{:else}<Maximize size={16}/>{/if} F11
        </button>

        {#if !isFullscreen}
          <button aria-expanded={showDetails} onclick={() => (showDetails = !showDetails)}>
            <SlidersHorizontal size={16}/> Controls
          </button>
        {/if}
      </div>
    </div>



    {#if connected && showClipboard}
      <section class="card clipboard" aria-label="Shared clipboard">
        <div class="row">
          <label><input type="checkbox" bind:checked={shareText}/> Share text both ways</label>
          <button onclick={() => sendHostClipboard()}>Host → desktop</button>
          <button onclick={copyReceivedClipboard} disabled={!clipboardReceivedText}>Desktop → host</button>
        </div>
        <span class="muted">While focused, sharing sends your current clipboard and future copies, including passwords. Disconnecting turns it off.</span>
        <div class="row">
          <input aria-label="Text to send to desktop clipboard" placeholder="Or enter text to send" bind:value={clipboardSendText} style="flex:1"/>
          <button onclick={() => sendClipboard(clipboardSendText)} disabled={!clipboardSendText}>Send</button>
          <span role="status">{clipboardNote}</span>
        </div>
      </section>
    {/if}
  </div>
  {#if error}
    <div role="alert" class="error-banner feedback">{error}
      <button onclick={() => error = ''}>Dismiss</button>
    </div>
  {:else if busy && busyMessage}
    <div class="feedback card" role="status">{busyMessage}</div>
  {:else if message}
    <div class="feedback card" role="status">{message}</div>
  {/if}

  {#if showDetails && !isFullscreen}
    <div class="card" style="padding: 12px 16px; margin: 0 0 8px;">
      {#if needsRecreation}
        <div class="row" style="margin: 0 0 10px;">
          <p class="session-warning" style="margin: 0;">
            Container configuration or display mounts changed. Recreate to apply (preserves archboat-home and creates a rollback snapshot).
          </p>
          <button
            class="primary"
            disabled={busy}
            onclick={() => runDesktopAction('Container recreated', recreateContainer, true)}
          >
            Recreate container
          </button>
        </div>
      {/if}
      {#if status?.health_issue}
        <p class="session-warning">{status.health_issue}</p>
      {/if}
      {#if status?.active_wm && status.active_wm !== wm}
        <p class="session-warning">{status.active_wm} is running. Stop it before switching to {wm}.</p>
      {:else if status?.installed && !status.manifest_current}
        <p class="session-warning">The saved desktop package list is out of date. Start the selected desktop or reinstall it to update the list.</p>
      {/if}
      {#if status?.gpu_renderer}<div class="renderer">Graphics · {status.gpu_renderer}</div>{/if}
      <div class="between" style="flex-wrap: wrap; gap: 12px;">
        <div class="row" style="gap: 8px;">
          <select aria-label="Window manager" bind:value={wm} disabled={busy || status?.running}>
            {#each ['xfce4','i3','openbox','bspwm','awesome','fluxbox','sway','hyprland','custom'] as name}
              <option value={name}>{name}</option>
            {/each}
          </select>
          <select aria-label="Stream quality" value={smooth ? 'smooth' : 'sharp'} onchange={e => changeQuality(e.currentTarget.value === 'smooth')}>
            <option value="sharp">Sharp · lossless</option>
            <option value="smooth">Smooth · adaptive</option>
          </select>
          {#if activeWm === 'hyprland'}
            <label title="Use the host arrow instead of the delayed video cursor. Reconnect to change.">
              <input type="checkbox" bind:checked={preferLocalCursor} disabled={connecting || connected} /> Local pointer
            </label>
          {/if}
          {#if wm === 'hyprland' && isolated}
            <label><input type="checkbox" bind:checked={renderNode} disabled={busy || status?.running}/> Allow GPU render node for Hyprland</label>
          {/if}
          {#if wm === 'custom'}
            <input aria-label="WM packages" placeholder="Packages" bind:value={customPackages} />
            <input aria-label="Startup argument array" placeholder='["mywm"]' bind:value={customCommand} />
          {/if}
          {#if !status?.running}
            <button
              class="primary"
              disabled={busy}
              onclick={() => runDesktopAction('Desktop installed', installSelected, false, `Installing ${wm} packages via pacman — this may take a few minutes…`)}
            >
              {busy ? 'Installing…' : `Install ${wm}`}
            </button>
          {/if}
          {#if status?.installed || status?.running}
            <button
              class="primary"
              disabled={busy || status.running}
              onclick={() => runDesktopAction('Desktop started', () => api.desktopStart())}
            >
              Start
            </button>
            <button
              disabled={busy || !status.running}
              onclick={() => runDesktopAction('Desktop stopped', () => api.desktopStop(), true)}
            >
              Stop
            </button>
            <button
              disabled={busy || !status.running}
              onclick={() => runDesktopAction('Desktop restarted', () => api.desktopRestart(), true)}
            >
              Restart
            </button>
            {#if status.healthy}
              <button onclick={() => runDesktopAction('Terminal launched', api.desktopTerminal)} disabled={busy}>Open terminal</button>
            {/if}
            {#if !isolated || usePrime}
              <button onclick={togglePrime} disabled={busy} aria-pressed={usePrime} title="Use NVIDIA for new terminals and archboat desktop exec commands">
                App PRIME {usePrime ? 'on' : 'off'}
              </button>
            {/if}
            <button
              class="danger"
              disabled={busy}
              onclick={() => runDesktopAction('Desktop disabled', () => api.desktopUninstall(), true)}
            >
              Uninstall
            </button>
          {/if}
          <span class="badge {status?.audio_ready ? 'pass' : 'warn'}">
            {status?.audio_ready ? 'PipeWire Audio' : 'Audio Off'}
          </span>
        </div>

      </div>
    </div>
  {/if}

  <div
    role="region" aria-label="Remote desktop. Press Ctrl+Shift+Esc to release input."
    class="desktop-viewport"
    class:captured={inputCaptured}
    onpointerdown={() => {
      if (overlay) hideToolbar();
      if (connected) inputCaptured = true;
    }}
  >
    {#if !connected && !connecting}
      <div class="desktop-placeholder">
        {#if !containerExists}
          <p class="muted" style="margin: 0 0 12px;">
            No ArchBoat container exists yet. Create one first to install and run a virtual desktop.
          </p>
          {#if openSetup}
            <button class="primary" onclick={openSetup}>
              Create container
            </button>
          {/if}
        {:else}
          <p class="muted" style="margin: 0 0 12px;">
            {canConnect
              ? (status?.running ? 'Your desktop is running.' : 'Connect to start the desktop session.')
              : 'Choose a window manager in Controls to install your desktop.'}
          </p>
          {#if canConnect}
            <button class="primary" onclick={connectDisplay} disabled={busy}>
              Connect
            </button>
          {/if}
        {/if}
      </div>
    {/if}
    <div class="screen-scroll" class:hidden={!connected && !connecting} bind:clientWidth={viewWidth} bind:clientHeight={viewHeight}>
      <div bind:this={screenEl} class="desktop-screen" class:local-cursor={localCursor}
        style:width={layout ? layout.width + 'px' : '100%'}
        style:height={layout ? layout.height + 'px' : '100%'}></div>
    </div>
  </div>
</div>

<style>
  .clipboard { display: grid; gap: 8px; margin: 0 0 8px; padding: 12px; }
  .tools { flex-shrink: 0; }
  .tools.overlay {
    position: absolute;
    inset: 0 0 auto;
    z-index: 3;
    max-height: 90%;
    overflow: auto;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }
  .tools.concealed { visibility: hidden; pointer-events: none; }
  button.toolbar-handle {
    position: absolute;
    z-index: 2;
    top: 0;
    left: 50%;
    transform: translateX(-50%);
    width: 96px;
    min-height: 0;
    height: 12px;
    padding: 0;
    border: 0;
    background: transparent;
  }
  .toolbar-handle::before {
    content: '';
    width: 56px;
    height: 4px;
    border-radius: 4px;
    background: #b0d7f4;
    box-shadow: 0 0 0 1px #142233ab;
  }
  .feedback {
    position: absolute;
    z-index: 4;
    bottom: 16px;
    left: 50%;
    transform: translateX(-50%);
    max-width: 90%;
    max-height: 40%;
    overflow: auto;
    margin: 0;
    padding: 8px 12px;
    background: var(--surface);
  }
  .feedback.card { pointer-events: none; }
  .desktop-root {
    position: relative;
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    height: 100%;
    overflow: hidden;
  }

  .session-name { max-width: 22vw; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .renderer { margin-bottom: 12px; color: var(--muted); }
  .desktop-viewport.captured { border-color: var(--accent); }

  .desktop-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px;
    padding: 8px 12px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 6px;
    margin-bottom: 8px;
    flex-shrink: 0;
    outline: none;
  }

  .desktop-root.fullscreen-mode .desktop-toolbar {
    border-radius: 0;
    border-left: none;
    border-right: none;
    border-top: none;
    margin-bottom: 0;
  }

  .desktop-viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    width: 100%;
    overflow: hidden;
    background: #0a0e12;
    border: 1px solid var(--border);
    border-radius: 6px;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .desktop-root.fullscreen-mode .desktop-viewport {
    border: none;
    border-radius: 0;
  }

  .screen-scroll {
    width: 100%;
    height: 100%;
    min-width: 0;
    overflow: auto;
    display: flex;
  }

  .desktop-screen {
    flex: none;
    margin: auto;
  }

  .session-warning { color: var(--warn); margin: 0 0 10px; }
  .session-name { text-transform: capitalize; }
  .match-view { white-space: nowrap; }

  /* Hyprland can advertise a nonempty, fully transparent cursor image.
     Override it only while the guest confirms its video cursor is hidden. */
  .desktop-screen.local-cursor :global(canvas) {
    cursor: default !important;
  }

  .screen-scroll.hidden {
    display: none;
  }

  .desktop-placeholder {
    background: #0a1526ee;
    border: 1px solid var(--border);
    border-radius: 12px;
    text-align: center;
    padding: 24px;
    max-width: 380px;
  }

  .desktop-viewport:has(.desktop-placeholder) {
    background: url('/harbor.png') center / cover;
  }

  .desktop-toolbar .row {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .desktop-root > .card, .clipboard {
    max-height: 36vh;
    overflow: auto;
  }
</style>
