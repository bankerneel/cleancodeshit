// The one place for movement. Reduced motion passes animate: false.
export const MOVE = "cubic-bezier(.65,0,.35,1)";
export const ARRIVE = "cubic-bezier(.22,1,.36,1)";

function clamp01(x: number): number {
  return Math.min(1, Math.max(0, x));
}

export function easeInOut(x: number): number {
  const t = clamp01(x);
  return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;
}

export function easeOut(x: number): number {
  const t = clamp01(x);
  return 1 - Math.pow(1 - t, 3);
}

export interface FrameClock {
  now(): number; request(fn: (at: number) => void): number; cancel(id: number): void;
}

function browserClock(): FrameClock | null {
  if (typeof requestAnimationFrame !== "function") return null;
  return {
    now: () => (
      typeof performance !== "undefined" && typeof performance.now === "function"
        ? performance.now()
        : Date.now()
    ),
    request: fn => requestAnimationFrame(fn),
    cancel: id => {
      if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id);
    },
  };
}

export class Tween {
  private readonly clock: FrameClock | null;
  private frameId: number | null = null;
  private draw: ((x: number) => void) | null = null;
  private active = false;
  private generation = 0;

  constructor(clock?: FrameClock) {
    this.clock = clock ?? browserClock();
  }

  get running(): boolean {
    return this.active;
  }

  private halt(): void {
    this.generation += 1;
    if (this.frameId !== null && this.clock !== null) this.clock.cancel(this.frameId);
    this.frameId = null;
    this.draw = null;
    this.active = false;
  }

  run(ms: number, draw: (x: number) => void, ease: (x: number) => number = easeInOut): void {
    this.halt();
    if (ms <= 0 || this.clock === null) {
      draw(1);
      return;
    }
    const clock = this.clock;
    const generation = this.generation;
    const start = clock.now();
    this.draw = draw;
    this.active = true;
    const step = (at: number) => {
      if (generation !== this.generation || !this.active) return;
      this.frameId = null;
      const time = typeof at === "number" ? at : clock.now();
      const progress = clamp01((time - start) / ms);
      if (progress >= 1) {
        const done = this.draw;
        this.active = false;
        this.draw = null;
        this.generation += 1;
        if (done) done(1);
        return;
      }
      const current = this.draw;
      if (current) current(clamp01(ease(progress)));
      if (generation !== this.generation || !this.active) return;
      this.frameId = clock.request(step);
    };
    const id = clock.request(step);
    if (generation === this.generation && this.active) this.frameId = id;
  }

  finish(): void {
    if (!this.active) return;
    const draw = this.draw;
    this.halt();
    if (draw) draw(1);
  }
}

export class NumberGlide {
  private value = 0;
  private readonly show: (value: number) => void;
  private readonly tween: Tween;

  constructor(show: (value: number) => void, clock?: FrameClock) {
    this.show = show;
    this.tween = new Tween(clock);
  }

  to(value: number, animate: boolean, ms = 400): void {
    const start = this.value;
    if (!animate || ms <= 0) {
      this.tween.run(0, () => {});
      this.value = value;
      this.show(value);
      return;
    }
    if (start === value) {
      this.tween.run(0, () => {});
      return;
    }
    this.tween.run(ms, x => {
      const next = start + (value - start) * x;
      const bounded = value >= start
        ? Math.min(value, Math.max(start, next))
        : Math.max(value, Math.min(start, next));
      this.value = bounded;
      this.show(bounded);
    }, easeOut);
  }

  get shown(): number {
    return this.value;
  }
}

export interface Box { left: number; top: number; width: number; height: number; }

function positiveBox(box: Box): boolean {
  return Number.isFinite(box.left) && Number.isFinite(box.top)
    && Number.isFinite(box.width) && Number.isFinite(box.height)
    && box.width > 0 && box.height > 0;
}

export function glideTransform(from: Box, to: Box): string {
  if (!positiveBox(from) || !positiveBox(to)) return "none";
  const dx = from.left - to.left;
  const dy = from.top - to.top;
  const sx = from.width / to.width;
  const sy = from.height / to.height;
  return `translate(${dx}px, ${dy}px) scale(${sx}, ${sy})`;
}

const runningGlides = new WeakMap<HTMLElement, Animation>();

function measure(node: HTMLElement): Box | null {
  if (typeof node.getBoundingClientRect !== "function") return null;
  const rect = node.getBoundingClientRect();
  return { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
}

export function glide(
  node: HTMLElement,
  change: () => void,
  options: { ms: number; animate: boolean },
): void {
  const canAnimate = options.animate
    && !globalThis.document?.hidden
    && options.ms > 0
    && typeof node.animate === "function";
  const from = canAnimate ? measure(node) : null;
  const previous = runningGlides.get(node);
  if (previous) {
    if (typeof previous.cancel === "function") previous.cancel();
    runningGlides.delete(node);
  }
  change();
  if (!canAnimate || from === null) return;
  const to = measure(node);
  if (to === null) return;
  const transform = glideTransform(from, to);
  if (transform === "none") return;
  const animation = node.animate(
    [{ transform }, { transform: "none" }],
    { duration: options.ms, easing: MOVE },
  );
  if (animation && typeof animation.cancel === "function") {
    runningGlides.set(node, animation);
  }
}

export function arrive(node: Element, frames: Keyframe[], ms: number, delay = 0): void {
  if (ms <= 0 || globalThis.document?.hidden || typeof node.animate !== "function") return;
  node.animate(frames, {
    duration: ms,
    delay,
    easing: ARRIVE,
    fill: "backwards",
  });
}
