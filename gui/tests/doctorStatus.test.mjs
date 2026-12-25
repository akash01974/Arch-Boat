import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const root = dirname(fileURLToPath(import.meta.url));

test('frontend uses snake_case CheckStatus matching doctor.rs serde serialization', () => {
  const apiTs = readFileSync(join(root, '../src/lib/api.ts'), 'utf8');
  const setup = readFileSync(join(root, '../src/components/SetupWizard.svelte'), 'utf8');
  const sandbox = readFileSync(join(root, '../src/components/SandboxView.svelte'), 'utf8');

  assert.match(apiTs, /status:\s*'pass'\s*\|\s*'warn'\s*\|\s*'fail'\s*\|\s*'not_applicable'/);
  assert.doesNotMatch(setup, /status\s*===\s*'(Pass|Warn|Fail|NotApplicable)'/);
  assert.doesNotMatch(sandbox, /status\s*===\s*'(Pass|Warn|Fail|NotApplicable)'/);
  assert.match(setup, /status\s*===\s*'fail'/);
  assert.match(setup, /status\s*===\s*'not_applicable'/);
  assert.match(sandbox, /status\s*===\s*'not_applicable'/);
});
