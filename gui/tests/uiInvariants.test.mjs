import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import test from 'node:test';

const guiDir = resolve(import.meta.dirname, '..');

test('Phase 4B UI invariants: shared constants, CSS tokens, clamps, loading state, and native dialogs', () => {
  const constantsPath = resolve(guiDir, 'src/lib/constants.ts');
  assert.equal(existsSync(constantsPath), true, 'shared constants.ts must exist');
  const constantsSrc = readFileSync(constantsPath, 'utf8');
  assert.match(constantsSrc, /export const RESOLUTIONS\b/);
  assert.match(constantsSrc, /export const DISPLAY_SCALES\b/);

  const appCss = readFileSync(resolve(guiDir, 'src/app.css'), 'utf8');
  assert.doesNotMatch(appCss, /\.grid-3\b/, 'unused .grid-3 rule should be removed');
  assert.match(appCss, /\.check-label\b/, '.check-label must be defined globally for SandboxView and other views');
  assert.match(appCss, /var\(--ok\)/, '--ok token should be used in app.css');
  assert.match(appCss, /var\(--danger\)/, '--danger token should be used in app.css');

  const apiSrc = readFileSync(resolve(guiDir, 'src/lib/api.ts'), 'utf8');
  assert.doesNotMatch(apiSrc, /desktopWorkArea|desktop_work_area/, 'dead desktop_work_area IPC should be removed');

  for (const rel of ['src/components/SetupWizard.svelte', 'src/components/SettingsView.svelte']) {
    const src = readFileSync(resolve(guiDir, rel), 'utf8');
    assert.doesNotMatch(
      src,
      /Math\.max\(host\.(?:total_ram_gb|cpu_cores),\s*64\)/,
      `${rel} must clamp to host resources instead of >=64`,
    );
  }

  const desktopSrc = readFileSync(resolve(guiDir, 'src/components/DesktopView.svelte'), 'utf8');
  assert.match(desktopSrc, /from '\.\.\/lib\/constants'/, 'DesktopView should import shared RESOLUTIONS');
  assert.doesNotMatch(desktopSrc, /const RESOLUTIONS\s*=/, 'DesktopView should not duplicate RESOLUTIONS');

  const settingsSrc = readFileSync(resolve(guiDir, 'src/components/SettingsView.svelte'), 'utf8');
  assert.match(settingsSrc, /from '\.\.\/lib\/constants'/, 'SettingsView should import shared constants');
  assert.doesNotMatch(settingsSrc, /const RESOLUTIONS\s*=/, 'SettingsView should not duplicate RESOLUTIONS');
  assert.doesNotMatch(settingsSrc, /const DISPLAY_SCALES\s*=/, 'SettingsView should not duplicate DISPLAY_SCALES');

  const logsSrc = readFileSync(resolve(guiDir, 'src/components/LogsView.svelte'), 'utf8');
  assert.match(logsSrc, /let loading = \$state/, 'LogsView should track loading state');

  for (const rel of [
    'src/components/SettingsView.svelte',
    'src/components/SandboxView.svelte',
    'src/components/AppsGrid.svelte',
    'src/components/PackagesView.svelte',
  ]) {
    const src = readFileSync(resolve(guiDir, rel), 'utf8');
    assert.doesNotMatch(src, /class="modal-backdrop"/, `${rel} should use native <dialog> instead of div.modal-backdrop`);
    assert.match(src, /<dialog\b/, `${rel} should render a native <dialog>`);
  }
});
