// Pure rectangle helpers for the layout checks. The pile lives in its own grid row, so these
// guard that no control, chip, checkbox or summary can ever share space with a pile label.

export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export function overlaps(a: Box, b: Box, pad = 0): boolean {
  return a.right > b.left - pad && a.left < b.right + pad && a.bottom > b.top - pad && a.top < b.bottom + pad;
}

export function intersection(a: Box, b: Box): Box | null {
  const box = {
    left: Math.max(a.left, b.left), top: Math.max(a.top, b.top),
    right: Math.min(a.right, b.right), bottom: Math.min(a.bottom, b.bottom),
  };
  return box.right > box.left && box.bottom > box.top ? box : null;
}

// The pieces whose rectangles touch any keep-out zone, within `pad` pixels.
export function keepOutViolations<T extends Box>(pieces: readonly T[], zones: readonly Box[], pad = 0): T[] {
  return pieces.filter(piece => zones.some(zone => overlaps(piece, zone, pad)));
}

// Horizontal gap between two boxes. Negative when they overlap in x.
export function horizontalGap(a: Box, b: Box): number {
  return a.left >= b.right ? a.left - b.right : b.left >= a.right ? b.left - a.right : -1;
}

// True when every corner of the box sits inside the circle, `inset` pixels from its edge.
export function insideCircle(box: Box, cx: number, cy: number, radius: number, inset = 0): boolean {
  const limit = radius - inset;
  return [box.left, box.right].every(x => [box.top, box.bottom].every(y => Math.hypot(x - cx, y - cy) <= limit));
}

// True for a computed color with no transparency, in the rgb() and rgba() forms browsers report.
export function isOpaqueColor(color: string): boolean {
  const match = /^rgba?\(\s*[\d.]+[,\s]+[\d.]+[,\s]+[\d.]+\s*(?:[,/]\s*([\d.]+)(%?)\s*)?\)$/.exec(color.trim());
  if (!match) return false;
  if (match[1] === undefined) return true;
  const alpha = parseFloat(match[1]) / (match[2] ? 100 : 1);
  return alpha >= 1;
}
