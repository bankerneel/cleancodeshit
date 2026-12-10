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
