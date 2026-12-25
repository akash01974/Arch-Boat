// noVNC 1.7 probes VideoDecoder at module evaluation, even if H.264 is never
// advertised. WebKitGTK can abort its WebProcess during that probe. Limit
// the workaround to this import and restore the WebView's property afterwards.
let loading: Promise<typeof import('@novnc/novnc')> | undefined;

async function importRfb() {
  const decoder = Object.getOwnPropertyDescriptor(window, 'VideoDecoder');
  if (!decoder?.configurable) return import('@novnc/novnc');
  Reflect.deleteProperty(window, 'VideoDecoder');
  try {
    return await import('@novnc/novnc');
  } finally {
    Object.defineProperty(window, 'VideoDecoder', decoder);
  }
}

export function loadRfb() {
  return loading ??= importRfb().catch(err => {
    loading = undefined;
    throw err;
  });
}
