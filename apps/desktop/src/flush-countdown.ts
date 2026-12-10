// The flush countdown on the Flush button itself. Pressing Flush starts
// three seconds; pressing it again stops and nothing is sent anywhere.
// When the three seconds run out, the caller runs the same confirm path it
// ran before (the sample clean, or the live controller confirm). This
// module only owns the timer and the button words. Timers are injectable
// so tests can drive every tick without waiting three real seconds.

export interface CountdownTimers {
  setTimeout: (fn: () => void, ms: number) => unknown;
  clearTimeout: (handle: unknown) => void;
}

export interface CountdownStart {
  preview: boolean;
  onTick: (remaining: number) => void;
  onDone: () => void;
}

// The words on the button while the countdown runs.
export function countdownLabel(remaining: number, preview: boolean): string {
  const seconds = Math.max(1, Math.ceil(remaining));
  return preview
    ? `Previewing in ${seconds}. Click to stop`
    : `Flushing in ${seconds}. Click to stop`;
}

// One press, one activation. A flush button activation is accepted only
// after the previous press was released (a pointer up or a key up) and at
// least the guard window has passed since the last accepted activation.
// A double click therefore never re-arms a stopped countdown, and held
// key auto-repeat (which fires activations with no release between them)
// is ignored. The countdown Stop button goes through the same guard:
// the click that started the countdown cannot stop it in the same breath.
export class PressGuard {
  private readonly windowMs: number;
  private lastAt: number | null = null;
  private released = true;
  private readonly heldKeys = new Set<string>();
  private readonly pressStartedAt = new Map<string, number>();
  private lastKeyboardKey: string | null = null;
  private focusGainedAt: number | null = null;

  constructor(windowMs = 600) {
    this.windowMs = windowMs;
  }

  release(): void {
    this.released = true;
  }

  accept(now: number = Date.now(), repeat = false): boolean {
    if (repeat) return false;
    if (this.lastAt !== null && now - this.lastAt < this.windowMs) return false;
    if (!this.released) return false;
    this.lastAt = now;
    this.released = false;
    return true;
  }

  // Keyboard tracking, fed from document keydown and keyup. A repeated
  // keydown marks that press stale: it began before any focus it may
  // have carried onto, and it must never arm or re-arm anything. A fresh
  // press counts once, until its keyup.
  keyDown(key: string, now: number = Date.now(), repeat = false): void {
    this.lastKeyboardKey = key;
    if (repeat) {
      this.pressStartedAt.delete(key);
      return;
    }
    if (!this.heldKeys.has(key)) this.pressStartedAt.set(key, now);
    this.heldKeys.add(key);
  }

  keyUp(key: string): void {
    this.heldKeys.delete(key);
    this.pressStartedAt.delete(key);
    this.release();
  }

  focusGained(now: number = Date.now()): void {
    this.focusGainedAt = now;
  }

  // Arming acceptance for a real click event. Keyboard-originated clicks
  // (detail 0 while a key is held, after a keydown we tracked) must come
  // from a press that started after the guarded button gained focus, so
  // a held Enter carried in from another button cannot arm it. Pointer
  // clicks, and synthetic clicks with no held key, use the time and
  // release guard above.
  acceptActivation(detail: number, now: number = Date.now()): boolean {
    if (detail === 0 && this.heldKeys.size > 0 && this.lastKeyboardKey !== null) {
      const started = this.pressStartedAt.get(this.lastKeyboardKey);
      if (started === undefined) return false;
      if (this.focusGainedAt !== null && started <= this.focusGainedAt) return false;
    }
    return this.accept(now);
  }

  // Stopping is never blocked by the guard window: any fresh pointer
  // activation stops at once, and a fresh (non-repeated) keyboard press
  // stops at once too, even inside the guard window and even when the
  // countdown was started by mouse. A held key repeating is not fresh:
  // its press record was deleted by the repeat keydown.
  stopActivationFresh(detail: number): boolean {
    if (detail === 0 && this.heldKeys.size > 0 && this.lastKeyboardKey !== null) {
      return this.pressStartedAt.has(this.lastKeyboardKey);
    }
    return true;
  }
}

// Preview exists only in sample mode. Live mode has no preview at all:
// whatever any checkbox says, the flag for labels and binding is false.
export function previewForMode(isSampleMode: boolean, previewChecked: boolean): boolean {
  return isSampleMode && previewChecked;
}

// What one countdown run is bound to, captured when it starts. At zero the
// current values must still match, or the flush aborts with nothing sent:
// a new scan, a new expiry, a changed selection, a changed typed word or
// a changed preview flag each mean the person is no longer looking at
// exactly what they confirmed.
export interface CountdownBinding {
  scanId: string;
  expiresAt: number | null;
  selectionIds: readonly string[];
  typed: string;
  preview: boolean;
}

export function countdownBindingMatches(
  captured: CountdownBinding, current: CountdownBinding,
): boolean {
  return captured.scanId === current.scanId
    && captured.expiresAt === current.expiresAt
    && captured.typed === current.typed
    && captured.preview === current.preview
    && captured.selectionIds.length === current.selectionIds.length
    && captured.selectionIds.every((id, index) => id === current.selectionIds[index]);
}

// A flush may only start with a non-empty bin, and a bin holding a danger
// item only after the exact word has been typed. The typed word is checked
// before the countdown starts, never during it.
export function flushReady(input: {
  count: number;
  hasDanger: boolean;
  typed: string;
}): boolean {
  return input.count > 0 && (!input.hasDanger || input.typed === "yes");
}

export class FlushCountdown {
  private readonly timers: CountdownTimers;
  private readonly seconds: number;
  private readonly intervalMs: number;
  private handle: unknown = null;
  private remainingValue = 0;
  private previewValue = false;

  constructor(
    timers: CountdownTimers = {
      setTimeout: (fn, ms) => setTimeout(fn, ms),
      clearTimeout: handle => clearTimeout(handle as ReturnType<typeof setTimeout>),
    },
    seconds = 3,
    intervalMs = 1000,
  ) {
    this.timers = timers;
    this.seconds = seconds;
    this.intervalMs = intervalMs;
  }

  get active(): boolean {
    return this.handle !== null;
  }

  get remaining(): number {
    return this.remainingValue;
  }

  get preview(): boolean {
    return this.previewValue;
  }

  get label(): string {
    return countdownLabel(this.remainingValue, this.previewValue);
  }

  // Start ticking. Returns false when a countdown is already running, so a
  // second press is always handled by stop, never by a restart.
  start(options: CountdownStart): boolean {
    if (this.active) return false;
    this.previewValue = options.preview;
    this.remainingValue = this.seconds;
    const step = () => {
      this.remainingValue -= 1;
      if (this.remainingValue <= 0) {
        this.handle = null;
        this.remainingValue = 0;
        options.onDone();
        return;
      }
      options.onTick(this.remainingValue);
      if (this.handle !== null) this.handle = this.timers.setTimeout(step, this.intervalMs);
    };
    // Active from the first tick, so the button can show its words at once.
    this.handle = this.timers.setTimeout(step, this.intervalMs);
    options.onTick(this.remainingValue);
    return true;
  }

  // Stop before the end. Returns true when there was something to stop.
  // No callback fires after a stop, and onDone never fires.
  stop(): boolean {
    if (!this.active) return false;
    this.timers.clearTimeout(this.handle);
    this.handle = null;
    this.remainingValue = 0;
    return true;
  }
}
