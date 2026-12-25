<script lang="ts">
  import { onMount } from 'svelte';
  import { ListFilter, Play, Plus, RefreshCw, Search, Trash, X } from '@lucide/svelte';
  import { api, type ContainerApp, type CustomApp } from '../lib/api';

  let apps = $state<ContainerApp[]>([]);
  let customApps = $state<CustomApp[]>([]);
  let sort = $state('usage');
  let filter = $state('');
  let loading = $state(false);
  let actionBusy = $state(false);
  let error = $state('');
  let modalError = $state('');
  let showAdd = $state(false);
  let newId = $state('');
  let newName = $state('');
  let newExec = $state('');
  let newPrime = $state(false);
  let dialogEl = $state<HTMLDialogElement>();

  async function refresh() {
    loading = true;
    error = '';
    try {
      const [a, c] = await Promise.all([api.listApps(), api.listCustomApps()]);
      apps = a;
      customApps = c;
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  async function launch(app: ContainerApp) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try {
      await api.launchApp(app.app_id, app.prime);
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      actionBusy = false;
    }
  }

  async function toggleExport(app: ContainerApp) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try {
      await api.toggleAppExport(app.app_id, !app.exported);
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      actionBusy = false;
    }
  }

  async function togglePrime(app: ContainerApp) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try {
      await api.toggleAppPrime(app.app_id, !app.prime);
      await refresh();
    } catch (e) {
      error = String(e);
    } finally {
      actionBusy = false;
    }
  }

  function parseExecArgv(line: string): string[] {
    // Minimal argv split: whitespace-separated, supports "double quotes" and 'single quotes'.
    const out: string[] = [];
    let cur = '';
    let quote: '"' | "'" | null = null;
    for (let i = 0; i < line.length; i++) {
      const ch = line[i];
      if (quote) {
        if (ch === quote) quote = null;
        else if (ch === '\\' && quote === '"' && i + 1 < line.length) { cur += line[++i]; }
        else cur += ch;
      } else {
        if (ch === '"' || ch === "'") quote = ch as '"' | "'";
        else if (/\s/.test(ch)) { if (cur) { out.push(cur); cur = ''; } }
        else cur += ch;
      }
    }
    if (quote) return [];
    if (cur) out.push(cur);
    return out;
  }

  function closeAdd() {
    if (dialogEl?.open) dialogEl.close();
    showAdd = false;
    modalError = '';
  }

  async function addCustom() {
    if (actionBusy) return;
    modalError = '';
    const exec_argv = parseExecArgv(newExec.trim());
    if (!newId.trim() || !newName.trim() || exec_argv.length === 0) {
      modalError = 'Custom app needs id, name, and command.';
      return;
    }
    actionBusy = true;
    try {
      await api.upsertCustomApp({
        id: newId.trim(),
        name: newName.trim(),
        exec_argv,
        icon: null,
        prime: newPrime,
      });
      newId = ''; newName = ''; newExec = ''; newPrime = false; closeAdd();
      await refresh();
    } catch (e) {
      modalError = String(e);
    } finally {
      actionBusy = false;
    }
  }

  async function removeCustom(id: string) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try {
      await api.removeCustomApp(id);
      await refresh();
    } catch (e) { error = String(e); }
    finally { actionBusy = false; }
  }

  async function launchCustom(app: CustomApp) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try { await api.launchCustomApp(app.id, app.prime); await refresh(); }
    catch (e) { error = String(e); }
    finally { actionBusy = false; }
  }

  async function toggleCustomPrime(app: CustomApp) {
    if (actionBusy) return;
    actionBusy = true;
    error = '';
    try {
      await api.upsertCustomApp({ ...app, prime: !app.prime });
      await refresh();
    } catch (e) { error = String(e); }
    finally { actionBusy = false; }
  }

  const filtered = $derived(
    (sort === 'name' ? [...apps].sort((a,b) => a.entry.name.localeCompare(b.entry.name)) : apps).filter((a) => {
      const q = filter.toLowerCase();
      return (
        a.entry.name.toLowerCase().includes(q) ||
        a.app_id.toLowerCase().includes(q) ||
        (a.entry.generic_name ?? '').toLowerCase().includes(q) ||
        (a.entry.comment ?? '').toLowerCase().includes(q)
      );
    }),
  );

  const filteredCustom = $derived(
    (sort === 'name' ? [...customApps].sort((a,b) => a.name.localeCompare(b.name)) : customApps).filter((a) => {
      const q = filter.toLowerCase();
      return a.name.toLowerCase().includes(q) || a.id.toLowerCase().includes(q);
    }),
  );

  function initial(name: string): string {
    return (name.trim()[0] ?? '?').toUpperCase();
  }

  $effect(() => {
    if (showAdd && dialogEl && !dialogEl.open) dialogEl.showModal();
  });

  onMount(refresh);
</script>

<div class="page-head">
  <div class="between">
    <div class="title-group">
      <h2>Applications</h2>
      <span class="muted count">{apps.length + customApps.length} available</span>
    </div>
    <div class="row toolbar">
      <div class="search-field">
        <Search size={15} aria-hidden="true" />
        <input aria-label="Filter applications" bind:value={filter} placeholder="Filter" />
      </div>
      <div class="sort-field">
        <ListFilter size={15} aria-hidden="true" />
        <select aria-label="Sort applications" bind:value={sort}>
          <option value="usage">Most used</option>
          <option value="name">A–Z</option>
        </select>
      </div>
      <button onclick={() => { modalError = ''; showAdd = !showAdd; }} aria-haspopup="dialog">
        <Plus size={15} aria-hidden="true" /> Add shortcut
      </button>
      <button onclick={refresh} disabled={loading} aria-busy={loading}>
        <span class:spin={loading}><RefreshCw size={15} aria-hidden="true" /></span> Refresh
      </button>
    </div>
  </div>
</div>

{#if error}
  <div class="error-banner" role="alert">{error}</div>
{/if}

{#if showAdd}
  <dialog
    class="modal-dialog dialog"
    aria-labelledby="shortcut-dialog-title"
    aria-describedby="shortcut-dialog-help"
    bind:this={dialogEl}
    oncancel={(e) => { e.preventDefault(); if (!actionBusy) closeAdd(); }}
  >
    <div class="dialog-head between">
      <div>
        <h3 id="shortcut-dialog-title">New shortcut</h3>
        <p class="muted" id="shortcut-dialog-help">Runs an argv command in the container, without a shell.</p>
      </div>
      <button class="icon-btn" aria-label="Close new shortcut dialog" onclick={closeAdd} disabled={actionBusy}>
        <X size={15} aria-hidden="true" />
      </button>
    </div>
    {#if modalError}
      <div class="error-banner" role="alert">{modalError}</div>
    {/if}
    <form onsubmit={(e) => { e.preventDefault(); addCustom(); }}>
      <div class="form-row">
        <label for="shortcut-id">ID</label>
        <input id="shortcut-id" bind:value={newId} placeholder="my-tool" autocomplete="off" />
      </div>
      <div class="form-row">
        <label for="shortcut-name">Name</label>
        <input id="shortcut-name" bind:value={newName} placeholder="My tool" autocomplete="off" />
      </div>
      <div class="form-row">
        <label for="shortcut-exec">Command</label>
        <input id="shortcut-exec" class="mono" bind:value={newExec} placeholder="/usr/bin/mytool --flag" autocomplete="off" />
      </div>
      <div class="form-help muted mono">argv split on whitespace; quotes group arguments</div>
      <div class="dialog-actions">
        <label class="check-label" for="shortcut-prime">
          <input id="shortcut-prime" type="checkbox" bind:checked={newPrime} /> Prime
        </label>
        <button type="button" onclick={closeAdd} disabled={actionBusy}>Cancel</button>
        <button type="submit" class="primary" disabled={actionBusy}><Plus size={15} aria-hidden="true" /> Save</button>
      </div>
    </form>
  </dialog>
{/if}

{#if filteredCustom.length > 0}
  <section class="section" aria-labelledby="custom-apps-heading">
    <div class="section-head">
      <h3 id="custom-apps-heading">Shortcuts</h3>
      <span class="muted count">{filteredCustom.length}</span>
    </div>
    <div class="app-list">
      {#each filteredCustom as app (app.id)}
        <div class="app-row with-command">
          <div class="app-icon-fallback" aria-hidden="true">{initial(app.name)}</div>
          <div class="app-meta">
            <strong>{app.name}</strong>
            <span class="muted mono detail">{app.id}</span>
          </div>
          <div class="app-command mono muted detail" title={app.exec_argv.join(' ')}>{app.exec_argv.join(' ')}</div>
          <div class="row actions">
            <button class="primary" disabled={actionBusy || loading} aria-label={`Launch ${app.name}`} onclick={() => launchCustom(app)}>
              <Play size={14} aria-hidden="true" /> Launch
            </button>
            <button disabled={actionBusy || loading} aria-pressed={app.prime} aria-label={`${app.prime ? 'Disable' : 'Enable'} Prime for ${app.name}`} onclick={() => toggleCustomPrime(app)}>
              Prime {app.prime ? 'on' : 'off'}
            </button>
            <button class="danger" disabled={actionBusy || loading} aria-label={`Remove ${app.name}`} onclick={() => removeCustom(app.id)}>
              <Trash size={14} aria-hidden="true" /> Remove
            </button>
          </div>
        </div>
      {/each}
    </div>
  </section>
{/if}

<section class="section" aria-labelledby="discovered-apps-heading">
  <div class="section-head">
    <h3 id="discovered-apps-heading">Discovered apps</h3>
    <span class="muted count">{filtered.length}</span>
  </div>
  <div class="app-list">
    {#each filtered as app (app.app_id)}
      <div class="app-row">
        {#if app.icon_data_url}
          <img class="app-icon" src={app.icon_data_url} alt="" />
        {:else}
          <div class="app-icon-fallback" aria-hidden="true">{initial(app.entry.name)}</div>
        {/if}
        <div class="app-meta">
          <div class="between name-line">
            <strong title={app.entry.name}>{app.entry.name}</strong>
            {#if app.exported}
              <span class="badge pass">Exported</span>
            {/if}
          </div>
          <span class="muted mono detail">{app.app_id}</span>
          <span class="muted detail">{app.source ?? 'system'}{app.launch_count ? ` · ${app.launch_count} launches` : ''}</span>
        </div>
        <div class="row actions">
          <button class="primary" disabled={actionBusy || loading} aria-label={`Launch ${app.entry.name}`} onclick={() => launch(app)}>
            <Play size={14} aria-hidden="true" /> Launch
          </button>
          <button disabled={actionBusy || loading} aria-pressed={app.exported} aria-label={`${app.exported ? 'Unexport' : 'Export'} ${app.entry.name}`} onclick={() => toggleExport(app)}>
            {app.exported ? 'Unexport' : 'Export'}
          </button>
          <button disabled={actionBusy || loading} aria-pressed={app.prime} aria-label={`${app.prime ? 'Disable' : 'Enable'} Prime for ${app.entry.name}`} onclick={() => togglePrime(app)}>
            Prime {app.prime ? 'on' : 'off'}
          </button>
        </div>
      </div>
    {/each}
  </div>
</section>

<style>
  .page-head {
    margin-bottom: 16px;
  }

  .title-group,
  .section-head {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }

  h2,
  h3,
  p {
    margin: 0;
  }

  h2 {
    font-size: 24px;
  }

  h3 {
    font-size: 13px;
    letter-spacing: 0.02em;
  }

  .count {
    font-size: 12px;
  }

  .toolbar {
    gap: 8px;
  }

  .toolbar :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .search-field,
  .sort-field {
    display: flex;
    align-items: center;
    gap: 4px;
    color: var(--muted);
  }

  .search-field input {
    width: 148px;
  }

  .sort-field select {
    padding-right: 4px;
  }

  .section {
    margin-bottom: 24px;
  }

  .section-head {
    padding: 0 4px 8px;
    border-bottom: 1px solid var(--border);
  }

  .app-list {
    display: flex;
    flex-direction: column;
  }

  .app-row {
    display: grid;
    grid-template-columns: 36px minmax(0, 1fr) auto;
    align-items: center;
    gap: 12px;
    padding: 12px 4px;
    border-bottom: 1px solid var(--border);
  }

  .app-row.with-command {
    grid-template-columns: 36px minmax(0, 1.2fr) minmax(0, 1fr) auto;
  }

  .app-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .name-line {
    justify-content: flex-start;
    gap: 8px;
  }

  .name-line strong {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .detail,
  .app-command {
    font-size: 11px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .actions {
    flex-wrap: nowrap;
  }

  .actions :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .dialog-head {
    align-items: flex-start;
    gap: 12px;
    margin-bottom: 16px;
  }

  .dialog-head p {
    font-size: 12px;
    margin-top: 4px;
  }

  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 4px;
  }

  .form-row {
    display: grid;
    grid-template-columns: 72px minmax(0, 1fr);
    align-items: center;
    gap: 12px;
    margin-bottom: 8px;
  }

  .form-row label {
    font-size: 12px;
    color: var(--muted);
  }

  .form-row input {
    width: 100%;
  }

  .form-help {
    font-size: 11px;
    margin: 4px 0 16px 84px;
  }

  .dialog-actions {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 8px;
    border-top: 1px solid var(--border);
    padding-top: 12px;
  }

  .dialog-actions :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-right: auto;
    font-size: 12px;
    color: var(--muted);
  }

  .spin {
    display: inline-flex;
    animation: rotate 1s linear infinite;
  }

  @keyframes rotate {
    to {
      transform: rotate(360deg);
    }
  }

  @media (max-width: 820px) {
    .page-head .between {
      align-items: flex-start;
      flex-direction: column;
      gap: 12px;
    }

    .toolbar {
      width: 100%;
    }

    .search-field {
      flex: 1;
    }

    .search-field input {
      width: 100%;
    }

    .app-row,
    .app-row.with-command {
      grid-template-columns: 32px minmax(0, 1fr);
      row-gap: 8px;
    }

    .app-command {
      grid-column: 2;
    }

    .actions {
      grid-column: 2;
      flex-wrap: wrap;
    }

    .form-row {
      grid-template-columns: minmax(0, 1fr);
      gap: 4px;
    }

    .form-help {
      margin-left: 0;
    }
  }
</style>
