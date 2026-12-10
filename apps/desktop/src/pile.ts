// The dump pile, ported from createPile in site/assets/app.js.
// Every scanned item is a label sized by its bytes and coloured by risk. The pile is capped,
// the sprites are drawn once per change, and a frame only moves and blits existing objects.
import { Packer, unitHash } from "./pack.ts";
import { byteScale, formatBytes, trimMap } from "./view.ts";
import type { Kind } from "./view.ts";

export interface PileEntry {
  id: string;
  label: string;
  kind: Kind;
  bytes: number;
  path: string;
}

interface Piece {
  id: string;
  key: string;
  label: string;
  kind: Kind;
  big: boolean;
  more: boolean;
  w: number;
  h: number;
  sprite: HTMLCanvasElement;
  x: number;
  y: number;
  angle: number;
  vy: number;
  va: number;
  targetY: number;
  targetAngle: number;
  falling: boolean;
  placed: boolean;
  landed: boolean;
  flying: boolean;
  distance: number;
  theta: number;
  delay: number;
  k: number;
  fx: number;
  fy: number;
  fAngle: number;
  fScale: number;
  fAlpha: number;
  // True while the piece is baked into the settled layer canvas.
  baked: boolean;
}

const INK = "#111216";
const PORCELAIN = "#F3F5F8";
const YELLOW = "#FFC83D";
const DIM = "#989BA5";
const RED = "#FF5A5C";
const FONT = '700 12px "Plex Mono", ui-monospace, monospace';
const MICRO = '700 8px "Plex Mono", ui-monospace, monospace';
const MORE_ID = "~more";
const MAX_DUST = 48;
const GRAVITY = 1650;
const VORTEX_END = 1.6;
const VORTEX_TRAVEL = 1.43;

function clamp(value: number, low: number, high: number): number {
  return value < low ? low : value > high ? high : value;
}

function roundRect(ctx: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number): void {
  ctx.beginPath();
  if (ctx.roundRect) ctx.roundRect(x, y, w, h, r);
  else ctx.rect(x, y, w, h);
}

export class Pile {
  private readonly ctx: CanvasRenderingContext2D | null;
  private readonly measure = document.createElement("canvas").getContext("2d");
  private readonly packer = new Packer();
  private readonly sprites = new Map<string, HTMLCanvasElement>();
  private readonly widths = new Map<string, number>();
  private readonly dustX = new Float32Array(MAX_DUST);
  private readonly dustY = new Float32Array(MAX_DUST);
  private readonly dustVX = new Float32Array(MAX_DUST);
  private readonly dustVY = new Float32Array(MAX_DUST);
  private readonly dustLife = new Float32Array(MAX_DUST);
  private dustCount = 0;
  private pieces: Piece[] = [];
  private entries: readonly PileEntry[] = [];
  private entryMore = 0;
  private largest = 0;
  private width = 0;
  private height = 0;
  private scale = 1;
  private reduced = false;
  private raf = 0;
  private drawRaf = 0;
  private last = 0;
  private running = false;
  private mark: ((id: string) => boolean) | null = null;
  private markDim = .28;
  private vortexT = -1;
  private vortexX = 0;
  private vortexY = 0;
  private vortexDone: (() => void) | null = null;
  private labelText = "";
  // Background plus every settled piece, rendered once and blitted per animated frame.
  private settledLayer: HTMLCanvasElement | null = null;
  private settledDirty = true;

  constructor(readonly canvas: HTMLCanvasElement) {
    this.ctx = canvas.getContext("2d", { alpha: false }) ?? canvas.getContext("2d");
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) this.stopLoop();
      else {
        this.kick();
        this.requestDraw();
      }
    });
  }

  get flushing(): boolean {
    return this.vortexT >= 0;
  }

  // The last real layout size. A hidden band (the review step) keeps its
  // pieces and size, so the pile is intact when the clean step shows it again.
  get size(): { width: number; height: number } {
    return { width: this.width, height: this.height };
  }

  get animating(): boolean {
    return this.running || this.flushing;
  }

  get description(): string {
    return this.labelText;
  }

  get visibleCount(): number {
    return this.pieces.length;
  }

  // Reduced motion and simple rendering show a static pile with no falling, glow tween or vortex.
  setStatic(reduced: boolean): void {
    if (this.reduced === reduced) return;
    this.reduced = reduced;
    if (!reduced) return;
    this.stopLoop();
    const hadVortex = this.vortexT >= 0;
    this.vortexT = -1;
    this.dustCount = 0;
    if (hadVortex) {
      this.pieces = this.pieces.filter(piece => !piece.flying);
      this.layout(false);
    }
    for (const piece of this.pieces) {
      piece.flying = false;
      this.snap(piece);
    }
    this.settledDirty = true;
    this.finishVortex();
    this.requestDraw();
  }

  // Match the canvas to its grid cell. The cell is the protected zone, so nothing else can overlap it.
  resize(width: number, height: number): void {
    const w = Math.max(0, Math.floor(width));
    const h = Math.max(0, Math.floor(height));
    // A collapsed band keeps the last layout instead of clearing the pile.
    if (!w || !h) return;
    const ratio = Math.min(2, window.devicePixelRatio || 1);
    // Cap the raster workload on large windows and software renderers.
    const scale = w * h ? Math.min(ratio, Math.sqrt(1_100_000 / (w * h))) : ratio;
    if (w === this.width && h === this.height && scale === this.scale) return;
    this.width = w;
    this.height = h;
    this.scale = scale;
    this.canvas.width = Math.max(1, Math.round(w * scale));
    this.canvas.height = Math.max(1, Math.round(h * scale));
    this.ctx?.setTransform(scale, 0, 0, scale, 0, 0);
    // Keep 8 px headroom so rotated chips near the top of the band never clip.
    this.packer.configure(w, Math.max(0, h - 8), w < 640 ? 6 : 8);
    this.sprites.clear();
    this.widths.clear();
    this.settledDirty = true;
    this.vortexT = -1;
    this.finishVortex();
    this.rebuild(false);
  }

  // The fonts can finish loading after the first sprites were drawn.
  refreshSprites(): void {
    this.sprites.clear();
    this.widths.clear();
    this.rebuild(false);
  }

  setMark(mark: ((id: string) => boolean) | null, dim = .28): void {
    this.mark = mark;
    this.markDim = dim;
    this.settledDirty = true;
    this.requestDraw();
  }

  // `entries` is largest first and already capped. `more` counts the items left off the pile.
  setEntries(entries: readonly PileEntry[], more: number): void {
    if (more === this.entryMore && this.sameEntries(entries)) return;
    this.entries = entries;
    this.entryMore = more;
    this.largest = entries.length ? entries[0].bytes : 0;
    this.rebuild(!this.reduced);
  }

  private sameEntries(next: readonly PileEntry[]): boolean {
    const now = this.entries;
    if (next.length !== now.length) return false;
    for (let i = 0; i < next.length; i++) {
      const a = next[i];
      const b = now[i];
      if (a.id !== b.id || a.bytes !== b.bytes || a.kind !== b.kind || a.label !== b.label || a.path !== b.path) return false;
    }
    return true;
  }

  // Suck the chips for these ids into the vortex, then settle the survivors. Resolves when it ends.
  flush(ids: ReadonlySet<string>, hiddenSelected: boolean): Promise<void> {
    this.settledDirty = true;
    const gone: Piece[] = [];
    for (const piece of this.pieces) {
      if (ids.has(piece.id) || (piece.more && hiddenSelected)) gone.push(piece);
    }
    if (this.reduced || !gone.length || !this.ctx || !this.width) {
      if (gone.length) {
        this.pieces = this.pieces.filter(piece => !gone.includes(piece));
        this.layout(false);
        this.requestDraw();
      }
      return Promise.resolve();
    }
    this.vortexX = this.width * .5;
    this.vortexY = this.height * .46;
    this.dustCount = 0;
    gone.forEach((piece, index) => {
      const x = piece.falling ? piece.fx : piece.x;
      const dx = x + piece.w / 2 - this.vortexX;
      const dy = (piece.y + piece.h / 2 - this.vortexY) / .62;
      piece.flying = true;
      piece.distance = Math.hypot(dx, dy);
      piece.theta = Math.atan2(dy, dx);
      piece.delay = .16 * index / Math.max(1, gone.length - 1);
      piece.k = 0;
      piece.fx = x;
      piece.fy = piece.y;
      piece.fAngle = piece.angle;
      piece.fScale = 1;
      piece.fAlpha = 1;
    });
    this.vortexT = 0;
    return new Promise(resolve => {
      this.vortexDone = resolve;
      this.kick();
    });
  }

  // Test hook: the pieces the pile would draw, with their rectangles.
  rectangles(): { id: string; x: number; y: number; w: number; h: number }[] {
    return this.pieces.map(piece => ({ id: piece.id, x: piece.x, y: piece.targetY, w: piece.w, h: piece.h }));
  }

  private finishVortex(): void {
    const done = this.vortexDone;
    this.vortexDone = null;
    if (done) done();
  }

  private textWidth(text: string, font: string): number {
    if (!this.measure) return text.length * 7;
    const key = `${font}|${text}`;
    const known = this.widths.get(key);
    if (known !== undefined) return known;
    this.measure.font = font;
    const width = this.measure.measureText(text).width;
    this.widths.set(key, width);
    trimMap(this.widths, 600);
    return width;
  }

  private fitText(text: string, width: number, font: string): string {
    if (this.textWidth(text, font) <= width) return text;
    let end = text.length;
    while (end > 1 && this.textWidth(`${text.slice(0, end)}...`, font) > width) end--;
    return `${text.slice(0, end)}...`;
  }

  private narrow(): boolean {
    return this.width < 640;
  }

  private sprite(entry: PileEntry | null, big: boolean, more: number): { sprite: HTMLCanvasElement; w: number; h: number; key: string } {
    const narrow = this.narrow();
    const kind: Kind = entry ? entry.kind : "stale";
    const size = entry ? formatBytes(entry.bytes) : "";
    const label = entry ? entry.label : `+${more} more`;
    const scale = entry ? byteScale(entry.bytes, this.largest) : 0;
    let w: number;
    let h: number;
    let text = label;
    if (big) {
      w = Math.round(Math.min(Math.max(80, this.width - 16), clamp(this.width * (narrow ? .6 : .34), 220, 400)));
      h = Math.round(clamp(this.height * .44, 66, 100));
    } else {
      h = Math.round(22 + 12 * scale) - (narrow ? 4 : 0);
      text = entry ? `${label}  ${size}` : label;
      const extra = kind === "danger" ? (narrow ? 68 : 96) : kind === "stale" && entry ? (narrow ? 42 : 48) : 0;
      const room = Math.max(80, this.width - 24);
      w = Math.round(clamp(this.textWidth(text, FONT) + 20 + extra, narrow ? 60 : 66, Math.min(room, 360)));
      text = this.fitText(text, w - 20 - extra, FONT);
    }
    const key = `${kind}|${big ? entry?.path : ""}|${text}|${w}|${h}|${this.scale}`;
    const cached = this.sprites.get(key);
    if (cached) return { sprite: cached, w, h, key };
    const canvas = document.createElement("canvas");
    canvas.width = Math.ceil(w * this.scale);
    canvas.height = Math.ceil(h * this.scale);
    const g = canvas.getContext("2d");
    if (g) {
      g.setTransform(this.scale, 0, 0, this.scale, 0, 0);
      g.textBaseline = "middle";
      if (big && entry) this.drawBig(g, entry, text, w, h);
      else this.drawChip(g, kind, text, w, h, !entry);
    }
    this.sprites.set(key, canvas);
    trimMap(this.sprites, 120);
    return { sprite: canvas, w, h, key };
  }

  private drawBig(g: CanvasRenderingContext2D, entry: PileEntry, label: string, w: number, h: number): void {
    g.fillStyle = YELLOW;
    roundRect(g, 0, 0, w, h, 8);
    g.fill();
    g.save();
    roundRect(g, 0, 0, w, h, 8);
    g.clip();
    g.beginPath();
    g.rect(0, 0, 44, h);
    g.clip();
    g.fillStyle = INK;
    for (let i = -h; i < 52; i += 14) {
      g.beginPath();
      g.moveTo(i, h);
      g.lineTo(i + 7, h);
      g.lineTo(i + 7 + h, 0);
      g.lineTo(i + h, 0);
      g.fill();
    }
    g.restore();
    const danger = entry.kind === "danger";
    const room = w - 56 - (danger ? 70 : 10);
    g.fillStyle = INK;
    g.font = FONT;
    g.fillText(this.fitText(label, room, FONT), 56, h * .24);
    g.font = `400 ${Math.round(h * .36)}px "Archivo Black", Impact, sans-serif`;
    g.fillText(formatBytes(entry.bytes), 56, h * .52, w - 56 - 10);
    g.font = MICRO;
    g.fillText(this.fitText(entry.path || entry.label, w - 56 - 10, MICRO), 56, h * .82);
    if (danger) {
      g.fillStyle = INK;
      roundRect(g, w - 64, 8, 56, 16, 3);
      g.fill();
      g.fillStyle = RED;
      g.font = MICRO;
      g.fillText("needs yes", w - 58, 16);
      g.strokeStyle = RED;
      g.lineWidth = 2;
      roundRect(g, 1, 1, w - 2, h - 2, 8);
      g.stroke();
    }
  }

  private drawChip(g: CanvasRenderingContext2D, kind: Kind, text: string, w: number, h: number, more: boolean): void {
    g.font = FONT;
    if (kind === "safe") {
      g.fillStyle = PORCELAIN;
      roundRect(g, 0, 0, w, h, 4);
      g.fill();
      g.strokeStyle = "rgba(17,18,22,.35)";
      g.lineWidth = 1;
      roundRect(g, .5, .5, w - 1, h - 1, 4);
      g.stroke();
      g.fillStyle = INK;
      g.fillText(text, 8, h / 2 + .5);
    } else if (kind === "caution") {
      g.fillStyle = YELLOW;
      roundRect(g, 0, 0, w, h, 4);
      g.fill();
      g.fillStyle = INK;
      g.fillText(text, 8, h / 2 + .5);
    } else if (kind === "danger") {
      g.fillStyle = YELLOW;
      roundRect(g, 0, 0, w, h, 4);
      g.fill();
      g.save();
      roundRect(g, 0, 0, w, h, 4);
      g.clip();
      g.fillStyle = INK;
      for (let j = -h; j < w; j += 16) {
        g.beginPath();
        g.moveTo(j, h);
        g.lineTo(j + 8, h);
        g.lineTo(j + 8 + h, 0);
        g.lineTo(j + h, 0);
        g.fill();
      }
      g.restore();
      const tab = this.narrow() ? 18 : 28;
      const tagX = w - tab - 42;
      g.fillStyle = INK;
      roundRect(g, 4, h / 2 - 9, Math.min(this.textWidth(text, FONT) + 8, Math.max(0, tagX - 8)), 18, 2);
      g.fill();
      g.fillStyle = PORCELAIN;
      g.fillText(text, 8, h / 2 + 1);
      g.fillStyle = INK;
      roundRect(g, tagX, h / 2 - 8, 42, 16, 2);
      g.fill();
      g.fillStyle = RED;
      g.font = MICRO;
      g.fillText("needs yes", tagX + 2, h / 2 + .5);
      g.fillStyle = RED;
      roundRect(g, w - tab, 0, tab, h, 4);
      g.fill();
      g.fillStyle = INK;
      g.font = '700 15px "Plex Mono", monospace';
      g.textAlign = "center";
      g.fillText("!", w - tab / 2, h / 2 + .5);
      g.textAlign = "left";
      g.strokeStyle = RED;
      g.lineWidth = 2;
      roundRect(g, 1, 1, w - 2, h - 2, 4);
      g.stroke();
    } else {
      g.fillStyle = INK;
      roundRect(g, 0, 0, w, h, 4);
      g.fill();
      g.strokeStyle = DIM;
      g.lineWidth = 1;
      g.setLineDash([3, 2]);
      roundRect(g, .5, .5, w - 1, h - 1, 4);
      g.stroke();
      g.setLineDash([]);
      g.fillStyle = PORCELAIN;
      g.fillText(text, 8, h / 2 + .5);
      if (!more) {
        g.fillStyle = DIM;
        g.font = MICRO;
        g.fillText("opt-in", w - 44, h / 2 + .5);
      }
    }
  }

  private makePiece(
    entry: PileEntry | null, big: boolean, more: number, known?: { sprite: HTMLCanvasElement; w: number; h: number; key: string },
  ): Piece {
    const made = known ?? this.sprite(entry, big, more);
    const id = entry ? entry.id : MORE_ID;
    return {
      id, key: made.key, label: entry ? entry.label : "", kind: entry ? entry.kind : "stale", big, more: !entry,
      w: made.w, h: made.h, sprite: made.sprite, x: 0, y: 0, angle: 0, vy: 0, va: 0, targetY: 0, targetAngle: 0,
      falling: false, placed: false, landed: false, flying: false, distance: 0, theta: 0, delay: 0, k: 0,
      fx: 0, fy: 0, fAngle: 0, fScale: 1, fAlpha: 1, baked: false,
    };
  }

  // Diff the entries against the pieces, keep survivors where they are and drop the new ones in.
  private rebuild(animate: boolean): void {
    if (!this.width || !this.height || !this.ctx) {
      this.pieces = [];
      return;
    }
    const previous = new Map<string, Piece>();
    for (const piece of this.pieces) previous.set(piece.id, piece);
    const next: Piece[] = [];
    for (let index = 0; index < this.entries.length; index++) {
      const entry = this.entries[index];
      const made = this.sprite(entry, index === 0, 0);
      const old = previous.get(entry.id);
      if (old && old.key === made.key && !old.flying) {
        next.push(old);
        continue;
      }
      const piece = this.makePiece(entry, index === 0, 0, made);
      if (old && !old.flying) this.inherit(piece, old);
      next.push(piece);
    }
    const oldMore = previous.get(MORE_ID);
    if (oldMore) next.push(oldMore);
    this.pieces = next;
    this.layout(animate);
    this.describe();
    this.kick();
    this.requestDraw();
  }

  // A re-drawn sprite keeps the position of the piece it replaces, so only real moves animate.
  private inherit(piece: Piece, old: Piece): void {
    piece.placed = old.placed;
    piece.landed = old.landed;
    piece.x = old.x;
    piece.y = old.y;
    piece.angle = old.angle;
    piece.vy = old.vy;
    piece.va = old.va;
    piece.targetY = old.targetY;
    piece.targetAngle = old.targetAngle;
    piece.falling = old.falling;
    piece.fx = old.fx;
  }

  // Place every piece, largest first. Settled pieces that keep their slot do not move.
  private layout(animate: boolean): void {
    this.packer.clear();
    let hidden = 0;
    const placed: Piece[] = [];
    for (const piece of this.pieces) {
      if (piece.more) continue;
      const preferred = piece.big ? this.packer.lowest(piece.w) : unitHash(piece.id) * (this.width - piece.w);
      if (!this.packer.place(piece.w, piece.h, preferred, this.narrow() ? 1 : 2)) {
        hidden++;
        continue;
      }
      this.settle(piece, this.packer.x, this.packer.base, animate);
      placed.push(piece);
    }
    const more = this.entryMore + hidden;
    const old = this.pieces.find(piece => piece.more);
    let moreChip: Piece | null = null;
    if (more > 0) {
      const probe = this.sprite(null, false, more);
      if (old && old.key === probe.key) {
        moreChip = old;
      } else {
        moreChip = this.makePiece(null, false, more, probe);
        if (old) this.inherit(moreChip, old);
      }
      if (this.packer.place(moreChip.w, moreChip.h, this.width, this.narrow() ? 1 : 2)) {
        this.settle(moreChip, this.packer.x, this.packer.base, animate);
        placed.push(moreChip);
      }
    }
    this.pieces = placed;
    this.settledDirty = true;
  }

  private settle(piece: Piece, x: number, base: number, animate: boolean): void {
    const targetY = this.height - base - piece.h;
    const unit = unitHash(piece.id + "r");
    const moved = !piece.placed || piece.x !== x || piece.targetY !== targetY;
    const oldX = piece.x;
    piece.x = x;
    piece.targetY = targetY;
    piece.targetAngle = this.reduced || !base || piece.big ? 0 : (unit - .5) * .11;
    if (!moved) return;
    if (!animate || this.reduced) {
      this.snap(piece);
    } else if (!piece.placed) {
      piece.y = -piece.h - unit * 80;
      piece.angle = (unit - .5) * .48;
      piece.vy = 90 + unit * 80;
      piece.va = (unit - .5) * 1.6;
      piece.fx = x;
      piece.falling = true;
    } else {
      if (!piece.falling) piece.fx = oldX;
      piece.y = Math.min(piece.y, targetY - 12 - unit * 12);
      piece.vy = 75;
      piece.falling = true;
    }
    piece.placed = true;
  }

  private snap(piece: Piece): void {
    piece.y = piece.targetY;
    piece.angle = piece.targetAngle;
    piece.vy = 0;
    piece.va = 0;
    piece.falling = false;
    piece.fx = piece.x;
  }

  private describe(): void {
    const first = this.entries[0];
    this.labelText = first
      ? `Pile of ${this.entries.length + this.entryMore} scanned items. Largest: ${first.label}, ${formatBytes(first.bytes)}.`
      : "Empty pile. Scan to fill it.";
    this.canvas.setAttribute("aria-label", this.labelText);
  }

  private active(): boolean {
    if (this.reduced) return false;
    if (this.dustCount || this.vortexT >= 0) return true;
    for (let i = 0; i < this.pieces.length; i++) if (this.pieces[i].falling) return true;
    return false;
  }

  private kick(): void {
    if (this.reduced || this.running || document.hidden || !this.active()) return;
    this.running = true;
    this.last = performance.now();
    this.raf = requestAnimationFrame(this.tick);
  }

  private stopLoop(): void {
    if (this.raf) cancelAnimationFrame(this.raf);
    this.raf = 0;
    this.running = false;
  }

  private requestDraw(): void {
    if (this.drawRaf || this.running || document.hidden) return;
    this.drawRaf = requestAnimationFrame(() => {
      this.drawRaf = 0;
      this.draw();
    });
  }

  private burst(piece: Piece): void {
    if (this.reduced) return;
    const count = Math.min(MAX_DUST, this.narrow() ? 20 : 24);
    for (let i = 0; i < count; i++) {
      const unit = unitHash(`${piece.id}:${i}`);
      this.dustX[i] = piece.x + 8 + unit * Math.max(1, piece.w - 16);
      this.dustY[i] = piece.targetY + piece.h * .9;
      this.dustVX[i] = (unit - .5) * 180;
      this.dustVY[i] = -30 - unitHash(`${piece.id}:y${i}`) * 80;
      this.dustLife[i] = 1;
    }
    this.dustCount = count;
  }

  private readonly tick = (now: number): void => {
    const dt = Math.min(.05, (now - this.last) / 1000 || .016);
    this.last = now;
    for (let i = 0; i < this.pieces.length; i++) {
      const piece = this.pieces[i];
      if (!piece.falling) continue;
      piece.vy += GRAVITY * dt;
      piece.y += piece.vy * dt;
      piece.angle += (piece.targetAngle - piece.angle) * Math.min(1, dt * 3) + piece.va * dt;
      piece.fx += (piece.x - piece.fx) * Math.min(1, dt * 13);
      if (piece.y >= piece.targetY) {
        this.snap(piece);
        this.settledDirty = true;
        if (piece.big && !piece.landed) {
          piece.landed = true;
          this.burst(piece);
        }
      }
    }
    for (let i = this.dustCount - 1; i >= 0; i--) {
      this.dustVY[i] += 520 * dt;
      this.dustX[i] += this.dustVX[i] * dt;
      this.dustY[i] += this.dustVY[i] * dt;
      this.dustLife[i] -= dt * 1.3;
      if (this.dustLife[i] <= 0) {
        // Swap with the last live particle so the arrays stay packed.
        const end = --this.dustCount;
        this.dustX[i] = this.dustX[end];
        this.dustY[i] = this.dustY[end];
        this.dustVX[i] = this.dustVX[end];
        this.dustVY[i] = this.dustVY[end];
        this.dustLife[i] = this.dustLife[end];
      }
    }
    if (this.vortexT >= 0) {
      this.vortexT += dt;
      for (let i = 0; i < this.pieces.length; i++) {
        const piece = this.pieces[i];
        if (!piece.flying) continue;
        const k = (this.vortexT - piece.delay) / VORTEX_TRAVEL;
        piece.k = k;
        if (k <= 0 || k >= 1) continue;
        const distance = piece.distance * (1 - k * k);
        piece.theta += dt * (1.65 + 405 / (distance + 56));
        piece.fx = this.vortexX + Math.cos(piece.theta) * distance - piece.w / 2;
        piece.fy = this.vortexY + Math.sin(piece.theta) * distance * .62 - piece.h / 2;
        piece.fAngle = piece.angle + k * piece.theta * .7;
        piece.fScale = 1 - .9 * k * k;
        piece.fAlpha = k > .82 ? (1 - k) / .18 : 1;
      }
      if (this.vortexT >= VORTEX_END) {
        this.vortexT = -1;
        this.pieces = this.pieces.filter(piece => !piece.flying);
        this.layout(true);
        this.finishVortex();
      }
    }
    this.draw();
    if (this.active()) {
      this.raf = requestAnimationFrame(this.tick);
    } else {
      this.running = false;
      this.raf = 0;
    }
  };

  private alphaFor(piece: Piece, marked: boolean): number {
    if (this.mark) return piece.more ? this.markDim : marked ? 1 : this.markDim;
    return piece.big || piece.kind === "danger" ? .95 : piece.kind === "caution" ? .82 : .78;
  }

  // Render the background and settled pieces once. Falling and flying pieces stay out
  // of the layer and are drawn live on top, so an animated frame blits one image
  // instead of transforming every chip on software renderers.
  private ensureSettled(): HTMLCanvasElement | null {
    if (!this.settledLayer) this.settledLayer = document.createElement("canvas");
    const layer = this.settledLayer;
    if (layer.width !== this.canvas.width || layer.height !== this.canvas.height) {
      layer.width = this.canvas.width;
      layer.height = this.canvas.height;
      this.settledDirty = true;
    }
    if (!this.settledDirty) return layer;
    const g = layer.getContext("2d");
    if (!g) return null;
    g.setTransform(this.scale, 0, 0, this.scale, 0, 0);
    g.fillStyle = INK;
    g.fillRect(0, 0, this.width, this.height);
    for (let i = 0; i < this.pieces.length; i++) {
      const piece = this.pieces[i];
      piece.baked = false;
      if (piece.falling || piece.flying) continue;
      const marked = this.mark !== null && !piece.more && this.mark(piece.id);
      this.blit(g, piece, piece.x, piece.y, piece.angle, 1, this.alphaFor(piece, marked), marked);
      piece.baked = true;
    }
    this.settledDirty = false;
    return layer;
  }

  private draw(): void {
    const ctx = this.ctx;
    if (!ctx || !this.width || !this.height) return;
    const dynamic = this.vortexT >= 0 || this.dustCount > 0 || this.pieces.some(piece => piece.falling);
    const layer = dynamic ? this.ensureSettled() : null;
    if (layer) {
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.drawImage(layer, 0, 0);
      ctx.setTransform(this.scale, 0, 0, this.scale, 0, 0);
      for (let i = 0; i < this.pieces.length; i++) {
        const piece = this.pieces[i];
        if (piece.baked || (piece.flying && this.vortexT >= 0)) continue;
        const x = piece.falling ? piece.fx : piece.x;
        const marked = this.mark !== null && !piece.more && this.mark(piece.id);
        this.blit(ctx, piece, x, piece.y, piece.angle, 1, this.alphaFor(piece, marked), marked);
      }
    } else {
      ctx.fillStyle = INK;
      ctx.fillRect(0, 0, this.width, this.height);
      for (let i = 0; i < this.pieces.length; i++) {
        const piece = this.pieces[i];
        if (piece.flying && this.vortexT >= 0) continue;
        const x = piece.falling ? piece.fx : piece.x;
        const marked = this.mark !== null && !piece.more && this.mark(piece.id);
        this.blit(ctx, piece, x, piece.y, piece.angle, 1, this.alphaFor(piece, marked), marked);
      }
    }
    if (this.dustCount) {
      ctx.fillStyle = PORCELAIN;
      for (let i = 0; i < this.dustCount; i++) {
        ctx.globalAlpha = Math.max(0, this.dustLife[i]);
        ctx.fillRect(this.dustX[i], this.dustY[i], 2, 2);
      }
      ctx.globalAlpha = 1;
    }
    if (this.vortexT < 0) return;
    this.spiral(ctx);
    for (let i = 0; i < this.pieces.length; i++) {
      const piece = this.pieces[i];
      if (!piece.flying || piece.k >= 1) continue;
      this.blit(ctx, piece, piece.fx, piece.fy, piece.fAngle, piece.fScale, piece.fAlpha, false);
    }
  }

  private blit(
    ctx: CanvasRenderingContext2D, piece: Piece, x: number, y: number, angle: number, scale: number, alpha: number,
    glow: boolean,
  ): void {
    // Axis-aligned chips need no transform stack, only the alpha reset.
    if (!glow && angle === 0 && scale === 1) {
      ctx.globalAlpha = alpha;
      ctx.drawImage(piece.sprite, x, y, piece.w, piece.h);
      ctx.globalAlpha = 1;
      return;
    }
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.translate(x + piece.w / 2, y + piece.h / 2);
    if (angle) ctx.rotate(angle);
    if (scale !== 1) ctx.scale(scale, scale);
    ctx.drawImage(piece.sprite, -piece.w / 2, -piece.h / 2, piece.w, piece.h);
    if (glow) {
      roundRect(ctx, -piece.w / 2 - 1, -piece.h / 2 - 1, piece.w + 2, piece.h + 2, 4);
      ctx.strokeStyle = YELLOW;
      ctx.globalAlpha = 1;
      ctx.lineWidth = 2;
      ctx.stroke();
    }
    ctx.restore();
  }

  private spiral(ctx: CanvasRenderingContext2D): void {
    const fade = Math.min(1, this.vortexT / .18) * clamp((VORTEX_END - this.vortexT) / .25, 0, 1);
    const reach = Math.min(this.width * .5, this.height * .42);
    for (let arm = 0; arm < 3; arm++) {
      ctx.beginPath();
      for (let i = 0; i <= 28; i++) {
        const t = i / 28;
        const radial = 7 + t * t * reach;
        const angle = this.vortexT * 6 + arm * (2 * Math.PI / 3) - t * 3.3;
        const x = this.vortexX + Math.cos(angle) * radial;
        const y = this.vortexY + Math.sin(angle) * radial * .62;
        if (i) ctx.lineTo(x, y);
        else ctx.moveTo(x, y);
      }
      ctx.globalAlpha = fade * (arm === 0 ? .62 : .3);
      ctx.strokeStyle = arm === 0 ? YELLOW : PORCELAIN;
      ctx.lineWidth = 1.5;
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
  }
}
