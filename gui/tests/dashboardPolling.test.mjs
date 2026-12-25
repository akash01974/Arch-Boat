import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const root = dirname(fileURLToPath(import.meta.url));

test('Dashboard polls via non-overlapping setTimeout and skips disk scans on background ticks', () => {
  const src = readFileSync(join(root, '../src/components/Dashboard.svelte'), 'utf8');
  assert.doesNotMatch(src, /setInterval\s*\(/);
  assert.match(src, /refresh\(false\)/);
  assert.match(src, /api\.getMetrics\(includeDisk\)/);
  assert.match(src, /if\s*\(refreshing\)\s*return;/);
  assert.match(src, /error\s*=\s*''/);
});
