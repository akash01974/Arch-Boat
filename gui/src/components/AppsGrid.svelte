<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type ContainerApp, type CustomApp } from '../lib/api';

  let apps = $state<ContainerApp[]>([]);
  let customApps = $state<CustomApp[]>([]);
  let sort = $state('usage');
  let filter = $state('');
  let loading = $state(false);
  let error = $state('');
  let showAdd = $state(false);
  let newId = $state('');
  let newName = $state('');
  let newExec = $state('');
  let newPrime = $state(false);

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
    error = '';
    try {
      await api.launchApp(app.app_id, app.prime);
      await refresh();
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

  async function addCustom() {
    error = '';
    const exec_argv = parseExecArgv(newExec.trim());
    if (!newId.trim() || !newName.trim() || exec_argv.length === 0) {
      error = 'Custom app needs id, name, and command.';
      return;
    }
    try {
      await api.upsertCustomApp({
        id: newId.trim(),
        name: newName.trim(),
        exec_argv,
        icon: null,
        prime: newPrime,
      });
      newId = ''; newName = ''; newExec = ''; newPrime = false; showAdd = false;
      await refresh();
    } catch (e) {
      error = String(e);
    }
  }

  async function removeCustom(id: string) {
    error = '';
    try {
      await api.removeCustomApp(id);
      await refresh();
    } catch (e) { error = String(e); }
  }

  async function launchCustom(app: CustomApp) {
    error = '';
    try { await api.launchCustomApp(app.id, app.prime); await refresh(); }
    catch (e) { error = String(e); }
  }

  async function toggleCustomPrime(app: CustomApp) {
    error = '';
    try {
      await api.upsertCustomApp({ ...app, prime: !app.prime });
      await refresh();
    } catch (e) { error = String(e); }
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

  onMount(refresh);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Applications</h2>
  <div class="row">
    <select aria-label="Sort applications" bind:value={sort}>
      <option value="usage">Most used</option>
      <option value="name">A–Z</option>
    </select>
    <input bind:value={filter} placeholder="Filter apps..." />
    <button onclick={() => (showAdd = !showAdd)}>{showAdd ? 'Close' : 'Add shortcut'}</button>
    <button onclick={refresh} disabled={loading}>Refresh</button>
  </div>
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}

{#if showAdd}
  <div class="card" style="margin-bottom: 14px;">
    <strong>Custom shortcut</strong>
    <div class="muted" style="margin: 6px 0 10px;">Runs an argv command inside the container (no shell). Example exec: <span class="mono">/usr/bin/mytool --flag</span></div>
    <div class="row" style="margin-bottom: 8px;">
      <input bind:value={newId} placeholder="id (e.g. my-tool)" />
      <input bind:value={newName} placeholder="Name" style="flex:1;" />
    </div>
    <div class="row" style="margin-bottom: 8px;">
      <input bind:value={newExec} placeholder="Command (argv, e.g. /usr/bin/htop)" style="flex:1;" />
      <label class="row" style="gap:6px;"><input type="checkbox" bind:checked={newPrime} /> Prime</label>
      <button class="primary" onclick={addCustom}>Save</button>
    </div>
  </div>
{/if}

{#if filteredCustom.length > 0}
  <h3 style="margin: 0 0 10px;">Custom shortcuts</h3>
  <div class="grid-3" style="margin-bottom: 16px;">
    {#each filteredCustom as app (app.id)}
      <div class="card" style="margin-bottom: 0;">
        <div class="row" style="margin-bottom: 8px; align-items: center;">
          <div class="app-icon-fallback">{initial(app.name)}</div>
          <div style="min-width:0;">
            <strong style="display:block;">{app.name}</strong>
            <div class="muted mono" style="font-size: 11px; overflow:hidden; text-overflow:ellipsis;">{app.id}</div>
          </div>
        </div>
        <div class="muted mono" style="margin-bottom: 10px; font-size: 11px; overflow:hidden; text-overflow:ellipsis;">{app.exec_argv.join(' ')}</div>
        <div class="row">
          <button class="primary" onclick={() => launchCustom(app)}>Launch</button>
          <button onclick={() => toggleCustomPrime(app)}>{app.prime ? 'Prime: ON' : 'Prime: OFF'}</button>
          <button class="danger" onclick={() => removeCustom(app.id)}>Remove</button>
        </div>
      </div>
    {/each}
  </div>
{/if}

<h3 style="margin: 0 0 10px;">Discovered apps</h3>
<div class="grid-3">
  {#each filtered as app (app.app_id)}
    <div class="card" style="margin-bottom: 0;">
      <div class="row" style="margin-bottom: 8px; align-items: flex-start;">
        {#if app.icon_data_url}
          <img class="app-icon" src={app.icon_data_url} alt="" />
        {:else}
          <div class="app-icon-fallback">{initial(app.entry.name)}</div>
        {/if}
        <div style="min-width:0; flex:1;">
          <div class="between" style="margin-bottom: 2px;">
            <strong style="display:block; overflow:hidden; text-overflow:ellipsis;">{app.entry.name}</strong>
            {#if app.exported}
              <span class="badge pass">Exported</span>
            {/if}
          </div>
          <div class="muted mono" style="font-size: 11px; overflow:hidden; text-overflow:ellipsis;">{app.app_id}</div>
          <div class="muted" style="font-size: 11px;">{app.source ?? 'system'}{app.launch_count ? ` · ${app.launch_count} launches` : ''}</div>
        </div>
      </div>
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
