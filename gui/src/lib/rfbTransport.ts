import type { RFBChannel } from '@novnc/novnc';

// noVNC flushes SetEncodings as a single message. Preserve the order of all
// pseudo-encodings (including cursor shape, fences, clipboard and resize).
function filterEncodings(bytes: Uint8Array, smooth: boolean): Uint8Array {
  if (bytes[0] !== 2 || bytes[1] !== 0 || bytes.length < 8) return bytes;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (bytes.length !== 4 + view.getUint16(2) * 4) return bytes;
  let end = 4;
  for (let pos = 4; pos < bytes.length; pos += 4) {
    const id = view.getInt32(pos);
    // TightPNG shares Tight's JPEG decoder. Exclude the entire family
    // and JPEG quality hints from lossless sessions. Keep ZRLE and Raw.
    const lossy = id === 7 || id === -260 || id === 21 || (id >= -32 && id <= -23);
    if (id === 50 || (!smooth && lossy)) continue;
    view.setInt32(end, id);
    end += 4;
  }
  view.setUint16(2, (end - 4) / 4);
  return bytes.subarray(0, end);
}

/** A single noVNC WebSocket-style connection over ordered Tauri IPC. */
export class RfbTransport implements RFBChannel {
  binaryType: BinaryType = 'arraybuffer';
  protocol = '';
  readyState: number = WebSocket.CONNECTING;
  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  smooth = false;

  private write: (data: Uint8Array) => Promise<void>;
  private disconnect: () => Promise<void>;
  private early: ArrayBuffer[] = [];
  private sendQueue: Promise<void> = Promise.resolve();
  private pendingMove: Uint8Array | null = null;
  private previousHover = false;
  private clipboardRemaining = 0;

  constructor(write: (data: Uint8Array) => Promise<void>, disconnect: () => Promise<void>) {
    this.write = write;
    this.disconnect = disconnect;
  }

  open() {
    if (this.readyState !== WebSocket.CONNECTING) return;
    this.readyState = WebSocket.OPEN;
    this.onopen?.(new Event('open'));
    for (const data of this.early) this.pushBytes(data);
    this.early = [];
  }

  pushBytes(data: ArrayBuffer) {
    if (this.readyState === WebSocket.CONNECTING) {
      // The server greeting can beat the invoke response and cursor setup.
      this.early.push(data);
    } else if (this.readyState === WebSocket.OPEN) {
      if (data.byteLength === 0) this.fail('Desktop stream ended');
      else this.onmessage?.(new MessageEvent('message', { data }));
    }
  }

  send(data: ArrayBuffer | ArrayBufferView | number[]) {
    if (this.readyState !== WebSocket.OPEN) return;
    // noVNC reuses the send buffer immediately after send() returns.
    let bytes: Uint8Array = ArrayBuffer.isView(data)
      ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice()
      : Array.isArray(data) ? Uint8Array.from(data) : new Uint8Array(data.slice(0));

    // Large ClientCutText payloads span flushes. Never interpret the tail of
    // plain or compressed clipboard data as an input or SetEncodings message.
    const continuation = this.clipboardRemaining > 0;
    if (continuation) {
      this.clipboardRemaining = Math.max(0, this.clipboardRemaining - bytes.length);
    } else if (bytes[0] === 6 && bytes.length >= 8) {
      const length = Math.abs(new DataView(bytes.buffer).getInt32(4));
      this.clipboardRemaining = Math.max(0, length + 8 - bytes.length);
    } else {
      bytes = filterEncodings(bytes, this.smooth);
    }

    // The first button-up packet could be a release. Only replace consecutive
    // unsent moves, never crossing a key, drag, fence or frame request.
    const hover = !continuation && bytes.length === 6 && bytes[0] === 5 && bytes[1] === 0;
    if (hover && this.pendingMove) {
      this.pendingMove.set(bytes);
      return;
    }
    this.pendingMove = hover && this.previousHover ? bytes : null;
    this.previousHover = hover;
    this.sendQueue = this.sendQueue.then(() => {
      if (this.pendingMove === bytes) this.pendingMove = null;
      if (this.readyState === WebSocket.OPEN) return this.write(bytes);
    }).catch((err) => this.fail(String(err)));
  }

  refreshFrame(width: number, height: number) {
    // Changing SetEncodings only affects future updates. Ask the server to
    // repaint unchanged regions that might still contain old JPEG artifacts.
    if (!width || !height) return;
    const bytes = new Uint8Array(10);
    bytes[0] = 3; // FramebufferUpdateRequest, incremental = false
    const view = new DataView(bytes.buffer);
    view.setUint16(6, width);
    view.setUint16(8, height);
    this.send(bytes);
  }

  fail(reason: string) {
    if (this.readyState === WebSocket.CLOSED) return;
    this.finish(false, reason);
  }

  close() {
    this.finish(true, '');
  }

  private finish(wasClean: boolean, reason: string) {
    if (this.readyState === WebSocket.CLOSED) return;
    this.readyState = WebSocket.CLOSED;
    this.early = [];
    this.pendingMove = null;
    void this.disconnect().catch(() => {});
    if (!wasClean) this.onerror?.(new Event('error'));
    this.onclose?.(new CloseEvent('close', { wasClean, reason }));
  }
}
