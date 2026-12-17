declare module '@novnc/novnc' {
  export interface RFBOptions {
    credentials?: {
      username?: string;
      password?: string;
      target?: string;
    };
    shared?: boolean;
    repeaterID?: string;
    wsProtocols?: string[];
  }

  export interface RFBChannel {
    send(data: ArrayBuffer | ArrayBufferView | number[]): void;
    close(code?: number, reason?: string): void;
    binaryType: BinaryType;
    protocol: string;
    readonly readyState: number;
    onopen: ((ev: Event) => void) | null;
    onmessage: ((ev: MessageEvent) => void) | null;
    onclose: ((ev: CloseEvent) => void) | null;
    onerror: ((ev: Event) => void) | null;
  }

  export default class RFB extends EventTarget {
    static messages: {
      clientEncodings(socket: unknown, encodings: number[]): void;
    };
    constructor(target: HTMLElement, urlOrChannel: string | RFBChannel, options?: RFBOptions);
    viewOnly: boolean;
    focusOnClick: boolean;
    clipViewport: boolean;
    dragViewport: boolean;
    scaleViewport: boolean;
    resizeSession: boolean;
    showDotCursor: boolean;
    background: string;
    qualityLevel: number;
    compressionLevel: number;
    disconnect(): void;
    sendCredentials(credentials: RFBOptions['credentials']): void;
    sendCtrlAltDel(): void;
    sendKey(keysym: number, code: string, down?: boolean): void;
    clipboardPasteFrom(text: string): void;
    focus(options?: FocusOptions): void;
    blur(): void;
  }
}
