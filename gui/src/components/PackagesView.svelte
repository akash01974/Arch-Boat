<script lang="ts">
  import { onMount } from 'svelte';
  import { Download, Eye, RefreshCw, Search, Trash, X } from '@lucide/svelte';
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
  let dialogEl = $state<HTMLDivElement>();

  async function refreshManifest() {
    busy = true;
    error = '';
    try {
      manifest = await api.getPackagesManifest();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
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
      pacmanResults = pacmanResults.map((p) => (p.name === name ? { ...p, installed: true } : p));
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
      pacmanResults = pacmanResults.map((p) => (p.name === name ? { ...p, installed: false } : p));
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

  $effect(() => {
    if (preview) dialogEl?.focus();
  });

  function onKeydown(event: KeyboardEvent) {
    if (preview && event.key === 'Escape' && !busy) preview = null;
  }

  onMount(refreshManifest);
</script>

<svelte:window onkeydown={onKeydown} />

<div class="page-head">
  <div class="between">
    <div class="title-group">
      <h2>Packages</h2>
      <span class="muted count">{manifest.pacman.length + manifest.aur.length} installed</span>
    </div>
    <div class="row toolbar">
      <button onclick={refreshManifest} disabled={busy}>
        <RefreshCw size={15} aria-hidden="true" /> Sync manifest
      </button>
    </div>
  </div>
</div>

{#if error && !preview}
  <div class="error-banner" role="alert">{error}</div>
{/if}

<form class="card search-card" onsubmit={(event) => { event.preventDefault(); runSearch(); }}>
  <div class="search-field">
    <Search size={15} aria-hidden="true" />
    <input aria-label="Search packages" bind:value={query} placeholder="Search Arch packages" />
  </div>
  <label class="check-label" for="include-aur">
    <input id="include-aur" type="checkbox" bind:checked={searchAur} /> Include AUR
  </label>
  <button type="submit" class="primary" disabled={busy}>
    <Search size={15} aria-hidden="true" /> Search
  </button>
</form>

{#if pacmanResults.length > 0}
  <section class="section" aria-labelledby="repo-results-heading">
    <div class="section-head">
      <h3 id="repo-results-heading">Official repository results</h3>
      <span class="muted count">{pacmanResults.length}</span>
    </div>
    <div class="package-list">
      {#each pacmanResults as item (`${item.repo}/${item.name}`)}
        <div class="package-row">
          <div class="package-meta">
            <div class="package-name-line">
              <strong>{item.repo}/{item.name}</strong>
              <span class="muted version">{item.version}</span>
              {#if item.installed}<span class="badge pass">Installed</span>{/if}
            </div>
            <span class="muted description">{item.description}</span>
          </div>
          <div class="row actions">
            {#if item.installed}
              <button class="danger" disabled={busy} aria-label={`Remove ${item.name}`} onclick={() => removePkg(item.name)}>
                <Trash size={14} aria-hidden="true" /> Remove
              </button>
            {:else}
              <button class="primary" disabled={busy} aria-label={`Install ${item.name}`} onclick={() => installRepoPkg(item.name)}>
                <Download size={14} aria-hidden="true" /> Install
              </button>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  </section>
{/if}

{#if aurResults.length > 0}
  <section class="section" aria-labelledby="aur-results-heading">
    <div class="section-head">
      <h3 id="aur-results-heading">AUR results</h3>
      <span class="muted count">{aurResults.length} · PKGBUILD review required</span>
    </div>
    <div class="package-list">
      {#each aurResults as item (item.name)}
        <div class="package-row">
          <div class="package-meta">
            <div class="package-name-line">
              <strong>aur/{item.name}</strong>
              <span class="muted version">{item.version}</span>
              <span class="muted votes">{item.num_votes} votes</span>
            </div>
            <span class="muted description">{item.description}</span>
          </div>
          <div class="row actions">
            <button class="primary" disabled={busy} aria-label={`Review and install ${item.name}`} onclick={() => openAurReview(item.name)}>
              <Eye size={14} aria-hidden="true" /> Review &amp; install
            </button>
          </div>
        </div>
      {/each}
    </div>
  </section>
{/if}

<div class="installed-grid">
  <section class="section" aria-labelledby="installed-repo-heading">
    <div class="section-head">
      <h3 id="installed-repo-heading">Official packages</h3>
      <span class="muted count">{manifest.pacman.length}</span>
    </div>
    <div class="package-list">
      {#each manifest.pacman as pkg (pkg)}
        <div class="package-row installed-row">
          <span class="mono installed-name" title={pkg}>{pkg}</span>
          <div class="row actions">
            <button class="danger" disabled={busy} aria-label={`Remove ${pkg}`} onclick={() => removePkg(pkg)}>
              <Trash size={14} aria-hidden="true" /> Remove
            </button>
          </div>
        </div>
      {:else}
        <p class="empty muted">No official packages installed.</p>
      {/each}
    </div>
  </section>

  <section class="section" aria-labelledby="installed-aur-heading">
    <div class="section-head">
      <h3 id="installed-aur-heading">AUR packages</h3>
      <span class="muted count">{manifest.aur.length}</span>
    </div>
    <div class="package-list">
      {#each manifest.aur as pkg (pkg)}
        <div class="package-row installed-row">
          <span class="mono installed-name" title={pkg}>{pkg}</span>
          <div class="row actions">
            <button disabled={busy} aria-label={`Review ${pkg}`} onclick={() => openAurReview(pkg)}>
              <Eye size={14} aria-hidden="true" /> Review
            </button>
            <button class="danger" disabled={busy} aria-label={`Remove ${pkg}`} onclick={() => removePkg(pkg)}>
              <Trash size={14} aria-hidden="true" /> Remove
            </button>
          </div>
        </div>
      {:else}
        <p class="empty muted">No AUR packages installed.</p>
      {/each}
    </div>
  </section>
</div>

{#if preview}
  <div class="modal-backdrop">
    <div
      class="modal dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="aur-dialog-title"
      aria-describedby="aur-dialog-help"
      tabindex="-1"
      bind:this={dialogEl}
    >
      <div class="dialog-head between">
        <div>
          <h3 id="aur-dialog-title">Review {preview.pkgname}</h3>
          <p class="muted" id="aur-dialog-help">Check the build files before running makepkg.</p>
        </div>
        <button class="icon-btn" aria-label="Close AUR review" disabled={busy} onclick={() => (preview = null)}>
          <X size={15} aria-hidden="true" />
        </button>
      </div>

      {#if error}
        <div class="error-banner" role="alert">{error}</div>
      {/if}
      {#if preview.dep_report.missing_aur_deps.length > 0}
        <div class="error-banner" role="alert">
          <strong>Missing AUR dependencies.</strong> Install these first: {preview.dep_report.missing_aur_deps.join(', ')}
        </div>
      {/if}

      <dl class="dependency-list">
        <div>
          <dt>Installed dependencies</dt>
          <dd>{preview.dep_report.satisfied_installed.join(', ') || 'None'}</dd>
        </div>
        <div>
          <dt>Repository dependencies</dt>
          <dd>{preview.dep_report.available_in_repos.join(', ') || 'None'}</dd>
        </div>
      </dl>

      <strong class="code-heading">PKGBUILD</strong>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="code-box review-code" role="region" tabindex="0" aria-label={`PKGBUILD for ${preview.pkgname}`}>{preview.pkgbuild}</pre>
      {#if preview.install_script}
        <strong class="code-heading">.install script</strong>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="code-box review-code" role="region" tabindex="0" aria-label={`Install script for ${preview.pkgname}`}>{preview.install_script}</pre>
      {/if}

      <div class="dialog-actions">
        <button onclick={() => (preview = null)} disabled={busy}>Cancel</button>
        <button
          class="primary"
          disabled={busy || preview.dep_report.missing_aur_deps.length > 0}
          aria-busy={busy}
          onclick={confirmAurBuild}
        >
          <Download size={15} aria-hidden="true" /> {busy ? 'Building…' : 'Approve & run makepkg'}
        </button>
      </div>
    </div>
  </div>
{/if}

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

  .toolbar,
  .actions {
    gap: 8px;
  }

  .toolbar :global(button),
  .actions :global(button),
  .dialog-actions :global(button) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }

  .search-card {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto auto;
    align-items: center;
    gap: 12px;
    margin-bottom: 24px;
    padding: 12px;
    background: var(--panel);
  }

  .search-field {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    color: var(--muted);
  }

  .search-field input {
    width: 100%;
    min-width: 0;
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }

  .section {
    margin-bottom: 24px;
  }

  .section-head {
    justify-content: space-between;
    padding: 0 4px 8px;
    border-bottom: 1px solid var(--border);
  }

  .package-list {
    display: flex;
    flex-direction: column;
  }

  .package-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: 16px;
    padding: 12px 4px;
    border-bottom: 1px solid var(--border);
  }

  .package-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }

  .package-name-line {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    min-width: 0;
  }

  .package-name-line strong {
    font-size: 13px;
    overflow-wrap: anywhere;
  }

  .version,
  .votes,
  .description {
    font-size: 12px;
  }

  .description {
    line-height: 1.5;
  }

  .actions {
    flex-wrap: nowrap;
  }

  .installed-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 24px;
  }

  .installed-grid .section {
    min-width: 0;
  }

  .installed-row {
    gap: 12px;
  }

  .installed-name {
    overflow: hidden;
    font-size: 12px;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .empty {
    padding: 12px 4px;
    font-size: 12px;
  }

  .dialog {
    max-width: 820px;
    background: var(--panel);
  }

  .dialog-head {
    align-items: flex-start;
    gap: 12px;
    margin-bottom: 16px;
  }

  .dialog-head h3 {
    font-size: 15px;
  }

  .dialog-head p {
    margin-top: 4px;
    font-size: 12px;
  }

  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 4px;
  }

  .dependency-list {
    display: grid;
    gap: 8px;
    margin: 0 0 16px;
    font-size: 12px;
  }

  .dependency-list div {
    display: grid;
    grid-template-columns: 144px minmax(0, 1fr);
    gap: 12px;
  }

  .dependency-list dt {
    color: var(--muted);
  }

  .dependency-list dd {
    margin: 0;
    overflow-wrap: anywhere;
  }

  .code-heading {
    display: block;
    margin: 12px 0 4px;
    font-size: 12px;
  }

  .review-code {
    max-height: 320px;
    margin: 0;
    tab-size: 2;
  }

  .dialog-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 16px;
    padding-top: 12px;
    border-top: 1px solid var(--border);
  }

  @media (max-width: 820px) {
    .page-head .between {
      align-items: flex-start;
      flex-direction: column;
      gap: 12px;
    }

    .search-card {
      grid-template-columns: minmax(0, 1fr) auto;
    }

    .search-field {
      grid-column: 1 / -1;
    }

    .package-row {
      grid-template-columns: minmax(0, 1fr);
      gap: 8px;
    }

    .actions {
      justify-content: flex-start;
      flex-wrap: wrap;
    }

    .installed-grid {
      grid-template-columns: minmax(0, 1fr);
    }

    .dependency-list div {
      grid-template-columns: minmax(0, 1fr);
      gap: 4px;
    }
  }
</style>
