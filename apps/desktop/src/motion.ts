// The one place for movement. Reduced motion passes animate: false.
export const MOVE = "cubic-bezier(.65,0,.35,1)";
export const ARRIVE = "cubic-bezier(.22,1,.36,1)";

export function easeInOut(x: number): number { return Math.min(1, Math.max(0, x)); }
export function easeOut(x: number): number { return Math.min(1, Math.max(0, x)); }

export interface FrameClock {
  now(): number; request(fn: (at: number) => void): number; cancel(id: number): void;
}

export class Tween {
  constructor(_clock?: FrameClock) {}
  run(_ms: number, draw: (x: number) => void, _ease: (x: number) => number = easeInOut): void { draw(1); }
  finish(): void {}
  get running(): boolean { return false; }
}

export class NumberGlide {
  private value = 0;
  private readonly show: (value: number) => void;
  constructor(show: (value: number) => void, _clock?: FrameClock) { this.show = show; }
  to(value: number, _animate: boolean, _ms = 400): void { this.value = value; this.show(value); }
  get shown(): number { return this.value; }
}

export interface Box { left: number; top: number; width: number; height: number; }

export function glideTransform(_from: Box, _to: Box): string { return "none"; }
export function glide(_node: HTMLElement, change: () => void, _options: { ms: number; animate: boolean }): void { change(); }
export function arrive(_node: Element, _frames: Keyframe[], _ms: number, _delay = 0): void {}
