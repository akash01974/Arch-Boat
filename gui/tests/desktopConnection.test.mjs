import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import { api } from '../src/lib/api.ts';

test('rapid reconnect serializes lifecycle operations and tags binary sends with the right channel', async () => {
  const calls = [];
  const gate = Promise.withResolvers();
  let id = 0;
  globalThis.window = { __TAURI_INTERNALS__: {
    transformCallback: () => ++id,
    invoke: async (cmd, args, options) => {
      calls.push([cmd, args.channel?.id ?? args.id ?? Number(options?.headers['X-ArchBoat-Channel'])]);
      if (cmd === 'desktop_send') assert.ok(args instanceof Uint8Array);
      if (cmd === 'desktop_connect' && args.channel.id === 1) await gate.promise;
    },
  } };
  const first = api.desktopConnection(() => {}, assert.fail);
  const second = api.desktopConnection(() => {}, assert.fail);
  const connecting = first.connect(false);
  const closing = first.disconnect();
  const reconnecting = second.connect(false);
  await setImmediate();
  assert.deepEqual(calls, [['desktop_connect', 1]]);
  gate.resolve();
  await Promise.all([connecting, closing, reconnecting]);
  await second.send(new Uint8Array([5, 0, 0, 3, 0, 7]));
  assert.deepEqual(calls, [
    ['desktop_connect', 1], ['desktop_disconnect', 1], ['desktop_connect', 2], ['desktop_send', 2],
  ]);
});

test('the receive window acknowledges consumed bytes without copying binary chunks', async () => {
  let channel;
  const messages = [], acks = [];
  globalThis.window = { __TAURI_INTERNALS__: {
    transformCallback: () => 17,
    invoke: async (cmd, args) => {
      if (cmd === 'desktop_connect') channel = args.channel;
      if (cmd === 'desktop_acknowledge') acks.push(args);
    },
  } };
  const connection = api.desktopConnection(data => messages.push(data), assert.fail);
  await connection.connect(false);
  const data = new ArrayBuffer(128 * 1024);
  for (let i = 0; i < 8; i++) channel.onmessage(data);
  assert.equal(messages[0], data);
  assert.equal(messages.length, 8);
  assert.deepEqual(acks, [{ id: 17, bytes: 524288 }, { id: 17, bytes: 524288 }]);
});
