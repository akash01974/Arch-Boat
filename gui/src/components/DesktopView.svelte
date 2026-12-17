<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { Maximize, Minimize, SlidersHorizontal, RefreshCw, Unplug, Keyboard, Clipboard } from '@lucide/svelte';
  import type { RFBChannel } from '@novnc/novnc';
  import RFB from '../lib/losslessRfb';
  import { api, type DesktopStatus } from '../lib/api';

  interface Props {
    onFullscreenChange?: (fullscreen: boolean) => void;
  }
  let { onFullscreenChange }: Props = $props();

  const RESOLUTIONS = ['auto', 'native', '1280x800', '1366x768', '1600x900', '1920x1080'] as const;

  class TauriChannelTransport implements RFBChannel {
    binaryType: BinaryType = 'arraybuffer';
    protocol = '';
    readyState: number = WebSocket.CONNECTING;
    onopen: ((ev: Event) => void) | null = null;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    onclose: ((ev: CloseEvent) => void) | null = null;
    onerror: ((ev: Event) => void) | null = null;

    private sendQueue: Promise<void> = Promise.resolve();
    // Set by cleanupRfb so a deliberate teardown can skip the backend disconnect IPC.
    notifyBackend = true;

    open() {
      if (this.readyState === WebSocket.CONNECTING) {
        this.readyState = WebSocket.OPEN;
        this.onopen?.(new Event('open'));
      }
    }

    pushBytes(bytes: Uint8Array) {
      if (this.readyState === WebSocket.CLOSED || this.readyState === WebSocket.CLOSING) return;
      if (this.readyState === WebSocket.CONNECTING) {
        this.open();
      }
      const copy = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
      this.onmessage?.(new MessageEvent('message', { data: copy }));
    }

    send(data: ArrayBuffer | ArrayBufferView | number[]) {
      if (this.readyState !== WebSocket.OPEN) return;
      let bytes: number[];
      if (data instanceof Uint8Array) {
        bytes = Array.from(data);
      } else if (ArrayBuffer.isView(data)) {
        bytes = Array.from(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
      } else if (data instanceof ArrayBuffer) {
        bytes = Array.from(new Uint8Array(data));
      } else {
        bytes = Array.from(data);
      }
      this.sendQueue = this.sendQueue
        .then(() => api.desktopSend(bytes))
        .catch((err) => {
          if (this.readyState === WebSocket.OPEN) {
            this.onerror?.(new Event('error'));
            this.fail(String(err));
          }
        });
    }

    fail(reason = 'Desktop bridge error') {
      if (this.readyState === WebSocket.CLOSED) return;
      this.readyState = WebSocket.CLOSED;
      this.onclose?.(new CloseEvent('close', { wasClean: false, reason }));
    }

    close() {
      if (this.readyState === WebSocket.CLOSED) return;
      this.readyState = WebSocket.CLOSED;
      if (this.notifyBackend) {
        void api.desktopDisconnect().catch(() => {});
      }
      this.onclose?.(new CloseEvent('close', { wasClean: true }));
    }
  }

  let status = $state<DesktopStatus | null>(null);
  let selectedResolution = $state<string>('auto');
  let usePrime = $state(false);
  let busy = $state(false);
  let connecting = $state(false);
  let connected = $state(false);
  let desktopTitle = $state('');
  let isFullscreen = $state(false);
  let toolbarOpen = $state(false);
  let toolbarTimer: ReturnType<typeof setTimeout> | undefined;
  const overlay = $derived(isFullscreen && connected);

  function revealToolbar() {
    clearTimeout(toolbarTimer);
    toolbarOpen = true;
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

  let wm = $state('xfce4');
  let renderNode = $state(false);
  let customPackages = $state('');
  let customCommand = $state('[]');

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
      cfg.desktop.custom_packages = customPackages.trim().split(/[,\s]+/);
    }
    await api.saveConfig(cfg);
    if ((await api.getStatus()).needs_reconciliation) {
      throw new Error('Desktop selection saved. Use Settings → Apply & Recreate to update device access, then install the desktop.');
    }
    await api.desktopInstall();
    if ((await api.getStatus()).needs_reconciliation) {
      throw new Error('Desktop installed. Use Settings → Apply & Recreate to mount the private display socket before connecting.');
    }
  }

  let screenEl: HTMLDivElement | null = null;
  let toolbarEl: HTMLDivElement | null = null;
  let rfb: RFB | null = null;
  let transport: TauriChannelTransport | null = null;

  // Monotonic guard: a newer connect/disconnect invalidates in-flight connectDisplay runs.
  let connectSeq = 0;

  async function refreshStatus() {
    try {
      const s = await api.desktopStatus();
      status = s;
      return s;
    } catch (e) {
      error = String(e);
      return null;
    }
  }

  function resetClipboard() {
    clipboardVersion++;
    lastShared = clipboardSendText = clipboardReceivedText = clipboardNote = '';
    showClipboard = shareText = false;
  }

  function cleanupRfb(skipBackendDisconnect = false) {
    resetClipboard();
    hideToolbar();
    if (transport) {
      transport.notifyBackend = !skipBackendDisconnect;
    }
    if (rfb) {
      try {
        rfb.disconnect();
      } catch {
        // ignore disconnect errors during teardown
      }
      rfb = null;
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

  function applyResizePolicy() {
    if (!rfb) return;
    rfb.scaleViewport = selectedResolution !== 'native';
    rfb.resizeSession = false;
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
    if (!screenEl) return;
    const seq = ++connectSeq;
    cleanupRfb(true);
    error = '';
    message = '';
    connecting = true;

    try {
      // Fully tear down any previous backend bridge before starting a new one.
      await api.desktopDisconnect().catch(() => {});
      if (seq !== connectSeq) return;

      const s = await refreshStatus();
      if (seq !== connectSeq) return;
      if (!s) {
        connecting = false;
        return;
      }
      if (!s.installed) {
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

      const chan = new TauriChannelTransport();
      transport = chan;

      const client = new RFB(screenEl, chan, { shared: true });
      // Hyprland already draws its pointer in the frame. A fallback dot would lead it.
      client.showDotCursor = false;
      client.scaleViewport = selectedResolution !== 'native';
      client.resizeSession = false;
      client.focusOnClick = true;
      client.background = '#0a0e12';

      client.addEventListener('connect', () => {
        connecting = false;
        connected = true;
        error = '';
        showDetails = false;
        applyResizePolicy();
      });

      client.addEventListener('disconnect', (ev: Event) => {
        if (client !== rfb) return;
        resetClipboard();
        const detail = (ev as CustomEvent<{ clean?: boolean }>).detail;
        connected = false;
        connecting = false;
        inputCaptured = false;
        if (detail && detail.clean === false && !error) {
          error = 'Desktop connection closed unexpectedly.';
        }
      });

      client.addEventListener('desktopname', (ev: Event) => {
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
      await api.desktopConnect((bytes) => chan.pushBytes(bytes));
      if (seq !== connectSeq) return;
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
    cleanupRfb(true);
    await api.desktopDisconnect().catch(() => {});
  }

  async function reconnectDisplay() {
    await disconnectDisplay();
    await connectDisplay();
  }

  async function runDesktopAction(
    label: string,
    fn: () => Promise<void>,
    disconnectFirst = false,
  ) {
    busy = true;
    error = '';
    message = '';
    try {
      if (disconnectFirst) {
        await disconnectDisplay();
      }
      await fn();
      message = `${label} completed.`;
      await refreshStatus();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function onResolutionChange() {
    applyResizePolicy();
    if (!selectedResolution || selectedResolution === 'auto' || selectedResolution === 'native') {
      return;
    }
    await runDesktopAction(`Resolution set to ${selectedResolution}`, () =>
      api.desktopSetResolution(selectedResolution),
    );
  }

  async function togglePrime() {
    const next = !usePrime;
    usePrime = next;
    await runDesktopAction(`NVIDIA PRIME ${next ? 'enabled' : 'disabled'}`, () =>
      api.desktopSetPrime(next),
    );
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
      if (overlay) revealToolbar();
      releaseInput();
    }
  }

  onMount(async () => {
    window.addEventListener('keydown', handleWindowKeydown, { capture: true });
    isFullscreen = await api.desktopIsFullscreen().catch(() => false);
    onFullscreenChange?.(isFullscreen);

    const { desktop } = await api.getConfig();
    wm = desktop.wm;
    usePrime = desktop.use_prime;
    renderNode = desktop.render_node;
    customPackages = desktop.custom_packages.join(' ');
    customCommand = JSON.stringify(desktop.custom_command);
    const s = await refreshStatus();
    if (s && !s.installed) {
      showDetails = true;
    } else if (s?.installed && s?.running && s?.socket_ready) {
      void connectDisplay();
    } else {
      showDetails = true;
    }
  });

  onDestroy(() => {
    clearTimeout(toolbarTimer);
    window.removeEventListener('keydown', handleWindowKeydown, { capture: true });
    if (isFullscreen) {
      void api.desktopSetFullscreen(false).catch(() => {});
      onFullscreenChange?.(false);
    }
    cleanupRfb();
    void api.desktopDisconnect().catch(() => {});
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
          <span class="badge pass">Connected</span>
        {:else if status?.running}
          <span class="badge warn">Running</span>
        {:else if status?.installed}
          <span class="badge">Stopped</span>
        {:else}
          <span class="badge fail">Not installed</span>
        {/if}

        <span class="session-name" title={desktopTitle || status?.backend || wm}>
          {desktopTitle || status?.backend || wm}
        </span>
      </div>

      <div class="row" style="gap: 8px;">
        <select aria-label="Desktop resolution" bind:value={selectedResolution} onchange={onResolutionChange} disabled={busy}>
          {#each RESOLUTIONS as res}
            <option value={res}>{res === 'auto' ? 'Fit window' : res === 'native' ? '100% (1:1)' : res}</option>
          {/each}
        </select>

        {#if connected}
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
  {:else if message}
    <div class="feedback card" role="status">{message}</div>
  {/if}

  {#if showDetails && !isFullscreen}
    <div class="card" style="padding: 12px 16px; margin: 0 0 8px;">
      {#if status?.gpu_renderer}<div class="renderer">Graphics · {status.gpu_renderer}</div>{/if}
      <div class="between" style="flex-wrap: wrap; gap: 12px;">
        <div class="row" style="gap: 8px;">
          <select aria-label="Window manager" bind:value={wm} disabled={busy || status?.running}>
            {#each ['xfce4','i3','openbox','bspwm','awesome','fluxbox','sway','hyprland','custom'] as name}
              <option value={name}>{name}</option>
            {/each}
          </select>
          {#if wm === 'hyprland'}
            <label><input type="checkbox" bind:checked={renderNode} /> Allow GPU render node in Isolated mode (required by Hyprland)</label>
          {/if}
          {#if wm === 'custom'}
            <input aria-label="WM packages" placeholder="Packages" bind:value={customPackages} />
            <input aria-label="Startup argument array" placeholder='["mywm"]' bind:value={customCommand} />
          {/if}
          {#if !status?.running}
            <button
              class="primary"
              disabled={busy}
              onclick={() => runDesktopAction('Install Desktop', installSelected)}
            >
              Install {wm}
            </button>
          {/if}
          {#if status?.installed}
            <button
              class="primary"
              disabled={busy || status.running}
              onclick={() => runDesktopAction('Start Desktop', () => api.desktopStart())}
            >
              Start
            </button>
            <button
              disabled={busy || !status.running}
              onclick={() => runDesktopAction('Stop Desktop', () => api.desktopStop(), true)}
            >
              Stop
            </button>
            <button
              disabled={busy || !status.running}
              onclick={() => runDesktopAction('Restart Desktop', () => api.desktopRestart(), true)}
            >
              Restart
            </button>
            <button onclick={togglePrime} disabled={busy}>
              PRIME: {usePrime ? 'On' : 'Off'}
            </button>
            <button
              class="danger"
              disabled={busy}
              onclick={() => runDesktopAction('Uninstall Desktop', () => api.desktopUninstall(), true)}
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
        <p class="muted" style="margin: 0 0 12px;">
          {status?.installed
            ? 'Connect to start the desktop session.'
            : 'Choose a window manager in Controls to install your desktop.'}
        </p>
        {#if status?.installed}
          <button class="primary" onclick={connectDisplay} disabled={busy}>
            Connect
          </button>
        {/if}
      </div>
    {/if}
    <div bind:this={screenEl} class="desktop-screen" class:hidden={!connected && !connecting}></div>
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

  .desktop-screen {
    width: 100%;
    height: 100%;
    overflow: hidden;
  }

  .desktop-screen.hidden {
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
