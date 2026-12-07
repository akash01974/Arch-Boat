<script lang="ts">
  import { onMount } from 'svelte';
  import {
    api,
    type AurPreview,
    type AurSearchEntry,
    type PackagesManifest,
    type PacmanSearchEntry,
  } from '../lib/api';

  let manifest = $state<PackagesManifest>({ pacman: [], aur: [] });
  let query = $state('');
  let searchAur = $state(false);
  let pacmanResults = $state<PacmanSearchEntry[]>([]);
  let aurResults = $state<AurSearchEntry[]>([]);
  let busy = $state(false);
  let error = $state('');
  let preview = $state<AurPreview | null>(null);

  async function refreshManifest() {
    try {
      manifest = await api.getPackagesManifest();
    } catch (e) {
      error = String(e);
    }
  }

  async function runSearch() {
    if (!query.trim()) return;
    busy = true;
    error = '';
    try {
      const res = await api.searchPackages(query.trim(), searchAur);
      pacmanResults = res.pacman;
      aurResults = res.aur;
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function installRepoPkg(name: string) {
    busy = true;
    error = '';
    try {
      manifest = await api.installPacman([name]);
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function removePkg(name: string) {
    busy = true;
    error = '';
    try {
      manifest = await api.removePackage([name]);
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function openAurReview(name: string) {
    busy = true;
    error = '';
    try {
      preview = await api.previewAur(name);
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function confirmAurBuild() {
    if (!preview) return;
    busy = true;
    error = '';
    try {
      manifest = await api.installReviewedAur(preview);
      preview = null;
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  onMount(refreshManifest);
</script>

<div class="between" style="margin-bottom: 14px;">
  <h2 style="margin: 0;">Packages</h2>
  <button onclick={refreshManifest} disabled={busy}>Sync Manifest</button>
</div>

{#if error}
  <div class="error-banner">{error}</div>
{/if}

<div class="card">
  <div class="row">
    <input
      bind:value={query}
      placeholder="Search Arch packages..."
      style="flex: 1;"
      onkeydown={(e) => e.key === 'Enter' && runSearch()}
    />
    <label class="row" style="gap: 6px;">
      <input type="checkbox" bind:checked={searchAur} />
      AUR
    </label>
    <button class="primary" onclick={runSearch} disabled={busy}>Search</button>
  </div>
</div>

{#if pacmanResults.length > 0}
  <div class="card">
    <h3 style="margin-top: 0;">Official Repo Results</h3>
    {#each pacmanResults as item}
      <div class="between" style="padding: 8px 0; border-bottom: 1px solid var(--border);">
        <div>
          <strong>{item.repo}/{item.name}</strong> <span class="muted">{item.version}</span>
          <div class="muted">{item.description}</div>
        </div>
        {#if item.installed}
          <button class="danger" disabled={busy} onclick={() => removePkg(item.name)}>Remove</button>
        {:else}
          <button class="primary" disabled={busy} onclick={() => installRepoPkg(item.name)}>Install</button>
        {/if}
      </div>
    {/each}
  </div>
{/if}

{#if aurResults.length > 0}
  <div class="card">
    <h3 style="margin-top: 0;">AUR Results (PKGBUILD Review Required)</h3>
    {#each aurResults as item}
      <div class="between" style="padding: 8px 0; border-bottom: 1px solid var(--border);">
        <div>
          <strong>aur/{item.name}</strong> <span class="muted">{item.version} (votes: {item.num_votes})</span>
          <div class="muted">{item.description}</div>
        </div>
        <button class="primary" disabled={busy} onclick={() => openAurReview(item.name)}>Review & Install</button>
      </div>
    {/each}
  </div>
{/if}

<div class="grid-2">
  <div class="card">
    <h3 style="margin-top: 0;">Installed Repo Packages ({manifest.pacman.length})</h3>
    {#each manifest.pacman as pkg}
      <div class="between" style="padding: 4px 0;">
        <span class="mono">{pkg}</span>
        <button class="danger" disabled={busy} onclick={() => removePkg(pkg)}>Remove</button>
      </div>
    {/each}
  </div>

  <div class="card">
    <h3 style="margin-top: 0;">Installed AUR Packages ({manifest.aur.length})</h3>
    {#each manifest.aur as pkg}
      <div class="between" style="padding: 4px 0;">
        <span class="mono">{pkg}</span>
        <div class="row">
          <button disabled={busy} onclick={() => openAurReview(pkg)}>Review</button>
          <button class="danger" disabled={busy} onclick={() => removePkg(pkg)}>Remove</button>
        </div>
      </div>
    {/each}
  </div>
</div>

{#if preview}
  <div class="modal-backdrop">
    <div class="modal">
      <h3 style="margin-top: 0;">AUR PKGBUILD Review: {preview.pkgname}</h3>
      {#if preview.dep_report.missing_aur_deps.length > 0}
        <div class="error-banner">
          Missing AUR-only dependencies (install these first): {preview.dep_report.missing_aur_deps.join(', ')}
        </div>
      {/if}
      <div class="muted" style="margin-bottom: 8px;">
        Installed deps: {preview.dep_report.satisfied_installed.join(', ') || 'none'} | Repo deps: {preview.dep_report.available_in_repos.join(', ') || 'none'}
      </div>
      <strong>PKGBUILD</strong>
      <pre class="code-box">{preview.pkgbuild}</pre>
      {#if preview.install_script}
        <strong>.install script</strong>
        <pre class="code-box">{preview.install_script}</pre>
      {/if}
      <div class="row" style="justify-content: flex-end; margin-top: 12px;">
        <button onclick={() => (preview = null)} disabled={busy}>Cancel</button>
        <button
          class="primary"
          disabled={busy || preview.dep_report.missing_aur_deps.length > 0}
          onclick={confirmAurBuild}
        >
          {busy ? 'Building...' : 'Approve & Run makepkg'}
        </button>
      </div>
    </div>
  </div>
{/if}
