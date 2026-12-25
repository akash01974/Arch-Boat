// noVNC measures its container in CSS pixels. Size that container instead of
// transforming its canvas, so noVNC uses the same scale for input and video.
export function pixelLayout(
  viewWidth: number, viewHeight: number, frameWidth: number, frameHeight: number,
  density: number, oneToOne: boolean,
) {
  if (!frameWidth || !frameHeight || !viewWidth || !viewHeight) return null;
  const scale = oneToOne ? 1 : Math.min(1, viewWidth * density / frameWidth, viewHeight * density / frameHeight);
  return {
    width: frameWidth * scale / density,
    height: frameHeight * scale / density,
    percent: Math.round(100 * scale),
  };
}

// A guest resize is a deliberate one-shot action. Resizing the window, opening
// Controls and connecting a viewer must never rewrite the guest resolution.
export function matchResolution(width: number, height: number, density: number) {
  const w = Math.round(width * density);
  const h = Math.round(height * density);
  return w >= 640 && w <= 7680 && h >= 480 && h <= 4320 ? w + 'x' + h : null;
}
