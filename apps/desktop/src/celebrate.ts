// The small celebration when a flush is fully done.
export interface Drop { angle: number; reach: number; size: number; categoryId: string; }

export function drops(_count = 26): Drop[] { return []; }

export class Celebration {
  constructor(_host: SVGSVGElement, _check: SVGPathElement) {}
  play(_options: { animate: boolean; dark: boolean }): void {}
  clear(): void {}
}
