import assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import { test } from 'node:test';
import { RfbTransport } from '../src/lib/rfbTransport.ts';

const pointer = (x, mask = 0) => [5, mask, 0, x, 0, 7];
const key = [4, 1, 0, 0, 0, 0, 0, 65];
const fence = [248, 0, 0, 0, 0, 0, 0, 1, 0];
const update = [3, 1, 0, 0, 0, 0, 4, 0, 3, 0];

function connection() {
  const sent = [];
  let closes = 0;
  const transport = new RfbTransport(async bytes => { sent.push([...bytes]); }, async () => { closes++; });
  return { transport, sent, closes: () => closes };
}

test('the RFB greeting waits for the bridge handshake and is delivered without a frame copy', () => {
  const { transport } = connection();
  const events = [];
  transport.onopen = () => events.push('open');
  transport.onmessage = ({ data }) => events.push(data);
  const greeting = new TextEncoder().encode('RFB 003.008\n').buffer;
  transport.pushBytes(greeting);
  assert.deepEqual(events, []);
  transport.open();
  assert.equal(events[0], 'open');
  assert.equal(events[1], greeting);
});

test('coalescing keeps every button, drag, release, key, request and protocol fence in order', async () => {
  const { transport, sent } = connection();
  transport.open();
  const burst = [
    pointer(1, 1), pointer(2, 1), pointer(3), pointer(4), pointer(5), fence,
    pointer(6), pointer(7), update, pointer(8), pointer(9), key, pointer(10, 8), pointer(11),
  ];
  for (const packet of burst) transport.send(packet);
  await setImmediate();
  assert.deepEqual(sent, burst.filter(packet => packet[3] !== 4));
});

test('slow writes only retain the last queued hover and never reuse the noVNC input buffer', async () => {
  const { promise, resolve } = Promise.withResolvers();
  const sent = [];
  const transport = new RfbTransport(async bytes => {
    await promise;
    sent.push([...bytes]);
  }, async () => {});
  transport.open();
  const reused = new Uint8Array(10);
  for (let n = 1; n <= 200; n++) {
    reused.set(pointer(n), 2);
    transport.send(new DataView(reused.buffer, 2, 6));
    if (n === 1) await setImmediate();
  }
  reused.fill(0);
  resolve();
  await setImmediate();
  assert.deepEqual(sent, [pointer(1), pointer(200)]);
});

test('EOF closes the channel once, drops queued data and tells noVNC about the failure', async () => {
  const { transport, sent, closes } = connection();
  const events = [];
  transport.onclose = e => events.push(e.wasClean);
  transport.open();
  transport.send(key);
  transport.pushBytes(new ArrayBuffer(0));
  transport.close();
  await setImmediate();
  assert.deepEqual(events, [false]);
  assert.equal(closes(), 1);
  assert.deepEqual(sent, []);
});

test('closing a channel cancels subsequent writes even after a delayed bridge failure', async () => {
  const { promise, reject } = Promise.withResolvers();
  let writes = 0, closes = 0;
  const transport = new RfbTransport(() => { writes++; return promise; }, async () => { closes++; });
  transport.open();
  transport.send(key);
  transport.send(key);
  await setImmediate();
  transport.close();
  reject(new Error('closed'));
  await setImmediate();
  assert.equal(writes, 1);
  assert.equal(closes, 1);
});

function advertise(...values) {
  const bytes = new Uint8Array(4 + 4 * values.length);
  bytes[0] = 2;
  const view = new DataView(bytes.buffer);
  view.setUint16(2, values.length);
  values.forEach((value, i) => view.setInt32(4 + i * 4, value));
  return bytes;
}

test('sharp mode removes lossy codecs without losing cursor, clipboard or resize support', async () => {
  const { transport, sent } = connection();
  transport.open();
  transport.send(advertise(1, 50, 7, -260, 16, 21, 0, -23, -32, -239, -223, 0xc0a1e5ce));
  await setImmediate();
  assert.deepEqual(sent, [[...advertise(1, 16, 0, -239, -223, 0xc0a1e5ce)]]);
});

test('smooth mode keeps Tight and excludes experimental video codecs', async () => {
  const { transport, sent } = connection();
  transport.smooth = true;
  transport.open();
  transport.send(advertise(1, 50, 7, -260, 16, 21, 0, -239));
  await setImmediate();
  assert.deepEqual(sent, [[...advertise(1, 7, -260, 16, 21, 0, -239)]]);
});

test('a clipboard fragment resembling an encoding list stays byte-for-byte intact', async () => {
  const { transport, sent } = connection();
  transport.open();
  const first = new Uint8Array(10240);
  first[0] = 6;
  const tail = advertise(7, 16, 0);
  new DataView(first.buffer).setInt32(4, -(first.length - 8 + tail.length));
  transport.send(first);
  transport.send(tail);
  transport.send(advertise(7, 16, 0));
  await setImmediate();
  assert.deepEqual(sent[1], [...tail]);
  assert.deepEqual(sent[2], [...advertise(16, 0)]);
});

test('switching back to sharp refreshes existing lossy pixels after renegotiation', async () => {
  const { transport, sent } = connection();
  transport.open();
  transport.smooth = true;
  transport.send(advertise(7, 16, 0, -25, -239));
  transport.smooth = false;
  transport.send(advertise(7, 16, 0, -23, -239));
  transport.refreshFrame(1920, 1080);
  await setImmediate();
  assert.deepEqual(sent, [
    [...advertise(7, 16, 0, -25, -239)],
    [...advertise(16, 0, -239)],
    [3, 0, 0, 0, 0, 0, 7, 128, 4, 56],
  ]);
});
