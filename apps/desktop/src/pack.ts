// Column-height packing for the dump pile, ported from createPile in site/assets/app.js.
// It allocates once per resize. Placing a chip writes into fields, so a placement never allocates.

export class Packer {
  heights = new Float32Array(1);
  width = 0;
  cap = 0;
  col = 8;
  // The last successful placement.
  x = 0;
  base = 0;
  private cols = 1;

  configure(width: number, cap: number, col: number): void {
    this.width = width;
    this.cap = cap;
    this.col = col;
    this.cols = Math.max(1, Math.ceil(width / col));
    if (this.heights.length !== this.cols) this.heights = new Float32Array(this.cols);
    else this.heights.fill(0);
  }

  clear(): void {
    this.heights.fill(0);
  }

  spanMax(x: number, w: number): number {
    const left = Math.max(0, Math.floor(x / this.col));
    const right = Math.min(this.cols - 1, Math.ceil((x + w) / this.col) - 1);
    let max = 0;
    for (let column = left; column <= right; column++) {
      if (this.heights[column] > max) max = this.heights[column];
    }
    return max;
  }

  // Raise the columns a chip covers, leaving a small gap above it.
  plot(x: number, w: number, base: number, h: number, gap: number): void {
    const first = Math.max(0, Math.floor(x / this.col));
    const last = Math.min(this.cols - 1, Math.ceil((x + w) / this.col) - 1);
    for (let column = first; column <= last; column++) this.heights[column] = base + h + gap;
  }

  // Land a chip near `preferred`, favouring low spans, and record the result in x and base.
  // Returns false when no span is low enough to stay under the cap.
  place(w: number, h: number, preferred: number, gap: number): boolean {
    const limit = Math.max(0, this.width - w);
    const wanted = Math.min(Math.max(preferred, 0), limit);
    let bestScore = Infinity;
    let bestX = 0;
    let bestBase = 0;
    for (let at = 0; at < this.width - w + this.col; at += this.col) {
      const candidate = Math.min(at, limit);
      const base = this.spanMax(candidate, w);
      if (base + h > this.cap) continue;
      const score = Math.abs(candidate - wanted) + base * 1.6;
      if (score < bestScore) {
        bestScore = score;
        bestX = candidate;
        bestBase = base;
      }
    }
    if (bestScore === Infinity) return false;
    this.x = bestX;
    this.base = bestBase;
    this.plot(bestX, w, bestBase, h, gap);
    return true;
  }

  // The x of the lowest span for a chip of this width, so the largest card can sit on the floor.
  lowest(w: number): number {
    let best = Infinity;
    let bestX = 0;
    const limit = Math.max(0, this.width - w);
    for (let at = 0; at < this.width - w + this.col; at += this.col) {
      const candidate = Math.min(at, limit);
      const base = this.spanMax(candidate, w);
      if (base < best) {
        best = base;
        bestX = candidate;
      }
    }
    return bestX;
  }
}

// A stable position in 0..1 from an id, so a chip lands where it did last time.
export function unitHash(text: string): number {
  let hash = 2166136261;
  for (let index = 0; index < text.length; index++) {
    hash ^= text.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 0) / 4294967296;
}
