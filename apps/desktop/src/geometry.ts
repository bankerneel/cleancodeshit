// Pure rectangle helpers for the dial layout checks in the Linux gate:
// each dial word must keep clear of the centre divider and stay inside
// the round dial face.

export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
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
