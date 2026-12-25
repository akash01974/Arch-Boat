import assert from 'node:assert/strict';
import { test } from 'node:test';
import { pixelLayout, matchResolution } from '../src/lib/desktopPixels.ts';

test('a full HD frame on a matching monitor is a one-to-one image', () => {
  const result = pixelLayout(1920, 1080, 1920, 1080, 1, false);
  assert.deepEqual(result, { width: 1920, height: 1080, percent: 100 });
});

test('fit never enlarges small guest pixels and preserves the framebuffer aspect ratio', () => {
  const fit = pixelLayout(1920, 1080, 1280, 800, 1, false);
  assert.deepEqual(fit, { width: 1280, height: 800, percent: 100 });
  const down = pixelLayout(960, 700, 1920, 1080, 1, false);
  assert.deepEqual(down, { width: 960, height: 540, percent: 50 });
});

test('1:1 uses monitor pixels on HiDPI displays and allows overflow on a small screen', () => {
  assert.deepEqual(pixelLayout(900, 520, 2560, 1440, 2, true),
    { width: 1280, height: 720, percent: 100 });
  assert.equal(pixelLayout(1280, 720, 1920, 1080, 1.5, false).percent, 100);
  assert.equal(pixelLayout(941, 640, 1920, 1080, 1, true).width, 1920);
});

test('explicit matching respects physical pixels and the server resolution limits', () => {
  assert.equal(matchResolution(963, 641, 2), '1926x1282');
  assert.equal(matchResolution(1536, 864, 1.25), '1920x1080');
  assert.equal(matchResolution(961, 641, 1.5), '1442x962');
  for (const [w, h, scale] of [[0,0,1], [639,480,1], [4096,2304,2], [880,440,1], [1000,900,NaN]]) {
    assert.equal(matchResolution(w, h, scale), null);
  }
});
