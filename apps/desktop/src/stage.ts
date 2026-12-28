// The stage: the one round button, what stands around it, and its words.
// It only draws the state it is given.
import { categoryName } from "./categories.ts";
import { categoryIcon, lookOf } from "./category-look.ts";
import { MOVE, NumberGlide, arrive } from "./motion.ts";
import { formatByteSize } from "./totals.ts";

export type Face = "scan" | "progress" | "presets" | "countdown" | "freed" | "clean" | "blank";

export interface StageState {
  face: Face;
  layout: "stage" | "split";
  title: string;
  text: string;
  // What the big figure says: the percent, or the bytes while cleaning.
  lead: "percent" | "bytes";
  percent: number | null;
  bytes: number | null;
  bytesWord: string;
  count: number | null;
  ring: number | null;
  checkingName: string;
  checkedText: string;
  chips: boolean;
  stopShown: boolean;
  stopDisabled: boolean;
  reducedMotion: boolean;
}

export interface StageElements {
  head: HTMLElement; title: HTMLElement; text: HTMLElement; dial: HTMLElement;
  faces: Record<Face, HTMLElement>; ring: SVGCircleElement;
  figure: HTMLElement; word: HTMLElement; count: HTMLElement; chips: HTMLElement;
  scanLine: HTMLElement; checkingName: HTMLElement; checkedText: HTMLElement; stop: HTMLButtonElement;
}

export function percentText(percent: number | null): string {
  return percent === null ? "Starting" : `${percent}%`;
}

export function fitDialText(node: HTMLElement, text: string): void {
  if (node.textContent === text) return;
  node.textContent = text;
  const size = text.length > 11 ? "smallest" : text.length > 7 ? "small" : "regular";
  if (node.dataset.sizeStep !== size) node.dataset.sizeStep = size;
}

export function chipSpot(index: number): { angle: number; side: "left" | "right" | "bottom" } {
  const angles = [55, 90, 125, 180, 235, 270, 305];
  const angle = angles[index] ?? 0;
  const side = angle === 180 ? "bottom" : angle <= 125 ? "right" : "left";
  return { angle, side };
}

export class Stage {
  private readonly els: StageElements;
  private readonly percentGlide: NumberGlide;
  private readonly bytesGlide: NumberGlide;
  private state: StageState | null = null;
  private lastFace: Face | undefined;
  private lastCounting: boolean | undefined;
  private lastTitle: string | undefined;
  private lastText: string | undefined;
  private lastTextHidden: boolean | undefined;
  private lastFigureWord: boolean | undefined;
  private lastFigureSize: boolean | undefined;
  private lastCount: string | undefined;
  private readonly water: SVGSVGElement | null;
  private lastWaterOffset: string | undefined;
  private lastRingOffset: string | undefined;
  private lastRingEmpty: boolean | undefined;
  private lastNoRing: boolean | undefined;
  private lastStill: boolean | undefined;
  private lastChipsHidden: boolean | undefined;
  private lastScanLineHidden: boolean | undefined;
  private lastStopHidden: boolean | undefined;
  private lastStopDisabled: boolean | undefined;
  private lastCheckingName: string | undefined;
  private lastCheckedText: string | undefined;
  private percentTarget: number | null | undefined;
  private bytesTarget: number | null | undefined;
  private lastBytesWord = "";
  private lastReducedMotion = false;
  private readonly spots: { node: HTMLElement; left: number; top: number }[] = [];
  private chipMoves: Animation[] = [];

  constructor(els: StageElements) {
    this.els = els;
    this.percentGlide = new NumberGlide(() => this.paint());
    this.bytesGlide = new NumberGlide(() => this.paint());
    this.water = els.dial.querySelector(".water");
    els.ring.setAttribute("pathLength", "1");
    this.buildChips();
  }

  private setText(node: HTMLElement, last: string | undefined, next: string): string | undefined {
    if (last === next) return last;
    node.textContent = next;
    return next;
  }

  private setHidden(node: HTMLElement, last: boolean | undefined, next: boolean): boolean | undefined {
    if (last === next) return last;
    node.hidden = next;
    return next;
  }

  private setDisabled(node: HTMLButtonElement, last: boolean | undefined, next: boolean): boolean | undefined {
    if (last === next) return last;
    node.disabled = next;
    return next;
  }

  private setClass(node: Element, last: boolean | undefined, name: string, next: boolean): boolean | undefined {
    if (last === next) return last;
    node.classList.toggle(name, next);
    return next;
  }

  private buildChips(): void {
    const ids = ["build", "packages", "containers", "agents", "models", "browsers", "editors"];
    for (let index = 0; index < ids.length; index++) {
      const id = ids[index];
      const spot = chipSpot(index);
      const radians = spot.angle * Math.PI / 180;
      const left = 50 + 42 * Math.sin(radians);
      const top = 50 - 42 * Math.cos(radians);
      const item = document.createElement("li");
      item.className = `stage-chip cat-${id}`;
      item.setAttribute("data-side", spot.side);
      item.style.left = `${left}%`;
      item.style.top = `${top}%`;
      const icon = document.createElement("span");
      icon.className = "stage-chip__icon";
      icon.setAttribute("aria-hidden", "true");
      icon.append(categoryIcon(id));
      const words = document.createElement("span");
      words.className = "stage-chip__words";
      const name = document.createElement("span");
      name.className = "stage-chip__name";
      name.textContent = categoryName(id);
      const examples = document.createElement("span");
      examples.className = "stage-chip__examples";
      examples.textContent = lookOf(id).examples;
      words.append(name, examples);
      item.append(icon, words);
      this.els.chips.append(item);
      this.spots.push({ node: item, left, top });
    }
  }

  // The chips come in one after another when the window opens. When a scan
  // starts they turn into the button, which is where the work now happens.
  private renderChips(state: StageState, animate: boolean): void {
    const before = this.lastChipsHidden;
    this.lastChipsHidden = !state.chips;
    if (before === this.lastChipsHidden) {
      if (!animate && this.chipMoves.length) {
        for (const move of this.chipMoves) move.cancel();
        this.chipMoves = [];
        this.els.chips.hidden = this.lastChipsHidden;
      }
      return;
    }
    for (const move of this.chipMoves) move.cancel();
    this.chipMoves = [];
    if (state.chips) {
      this.els.chips.hidden = false;
      if (!animate) return;
      this.spots.forEach(({ node }, index) => {
        arrive(node, [{ opacity: 0, transform: "scale(.7)" }, { opacity: 1, transform: "none" }], 420, 80 + index * 40);
      });
      return;
    }
    if (before === undefined || !animate || typeof this.els.chips.animate !== "function") {
      this.els.chips.hidden = true;
      return;
    }
    // Lengths are in cqw, a hundredth of the map's width.
    this.chipMoves = this.spots.map(({ node, left, top }) => {
      const x = 50 - left;
      const y = 50 - top;
      return node.animate([
        { transform: "none", opacity: 1 },
        { transform: `translate(${x * .55 + y * .35}cqw, ${y * .55 - x * .35}cqw) scale(.7)`, opacity: .9, offset: .55 },
        { transform: `translate(${x}cqw, ${y}cqw) scale(.15)`, opacity: 0 },
      ], { duration: 600, easing: MOVE, fill: "forwards" });
    });
    const last = this.chipMoves[this.chipMoves.length - 1];
    last.onfinish = () => {
      if (this.lastChipsHidden) this.els.chips.hidden = true;
      for (const move of this.chipMoves) move.cancel();
      this.chipMoves = [];
    };
  }

  private paint(): void {
    const state = this.state;
    if (!state) return;
    let figureText: string;
    let wordText: string;
    if (state.lead === "percent") {
      figureText = state.percent === null
        ? percentText(null)
        : percentText(Math.round(this.percentGlide.shown));
      if (state.bytes === null) {
        wordText = "";
      } else {
        const size = formatByteSize(this.bytesGlide.shown);
        wordText = state.bytesWord ? `${size} ${state.bytesWord}` : size;
      }
    } else {
      figureText = formatByteSize(state.bytes === null ? null : this.bytesGlide.shown);
      wordText = state.bytesWord;
    }
    fitDialText(this.els.figure, figureText);
    const isWord = !/^\d/.test(figureText);
    this.lastFigureWord = this.setClass(this.els.figure, this.lastFigureWord, "is-word", isWord);
    this.lastFigureSize = this.setClass(this.els.figure, this.lastFigureSize, "is-size", state.lead === "bytes");
    fitDialText(this.els.word, wordText);
  }

  render(state: StageState, settle = false): void {
    this.state = state;
    const still = state.reducedMotion || document.hidden;
    const animate = !still && !settle;
    const previousFace = this.lastFace;
    if (previousFace !== state.face) {
      for (const [face, node] of Object.entries(this.els.faces)) {
        node.hidden = face !== state.face;
      }
      this.lastFace = state.face;
      this.els.dial.dataset.face = state.face;
      this.lastCounting = this.setClass(
        this.els.dial, this.lastCounting, "is-counting", state.face === "countdown",
      );
      if (previousFace !== undefined && animate) {
        arrive(this.els.faces[state.face], [{ opacity: 0 }, { opacity: 1 }], 180);
      }
    }

    this.lastTitle = this.setText(this.els.title, this.lastTitle, state.title);
    this.lastText = this.setText(this.els.text, this.lastText, state.text);
    this.lastTextHidden = this.setHidden(this.els.text, this.lastTextHidden, state.text === "");
    const countText = state.count === null ? "" : String(state.count);
    this.lastCount = this.setText(this.els.count, this.lastCount, countText);
    this.lastScanLineHidden = this.setHidden(this.els.scanLine, this.lastScanLineHidden, !state.stopShown);
    this.lastStopHidden = this.setHidden(this.els.stop, this.lastStopHidden, !state.stopShown);
    this.lastStopDisabled = this.setDisabled(this.els.stop, this.lastStopDisabled, state.stopDisabled);
    this.lastCheckingName = this.setText(this.els.checkingName, this.lastCheckingName, state.checkingName);
    this.lastCheckedText = this.setText(this.els.checkedText, this.lastCheckedText, state.checkedText);
    this.renderChips(state, animate);

    const progress = state.ring === null ? 0 : Math.min(1, Math.max(0, state.ring));
    const offset = String(1 - progress);
    if (offset !== this.lastRingOffset) {
      this.els.ring.setAttribute("stroke-dashoffset", offset);
      this.lastRingOffset = offset;
    }
    if (state.face === "progress" && state.lead === "bytes" && offset !== this.lastWaterOffset) {
      this.water?.setAttribute("stroke-dashoffset", offset);
      this.lastWaterOffset = offset;
    }
    // The countdown runs its last second down to nothing in plain sight.
    const empty = state.ring === null || (progress === 0 && state.face !== "countdown");
    this.lastRingEmpty = this.setClass(this.els.ring, this.lastRingEmpty, "is-empty", empty);
    this.lastNoRing = this.setClass(this.els.dial, this.lastNoRing, "no-ring", state.ring === null);

    this.lastStill = this.setClass(this.els.dial, this.lastStill, "is-still", still);
    settle ||= !this.lastReducedMotion && still;
    // Another word means another count, "found" and then "freed", so the
    // number starts over and does not run back from the old one.
    if (state.bytesWord !== this.lastBytesWord) {
      this.lastBytesWord = state.bytesWord;
      this.bytesTarget = null;
      this.bytesGlide.to(0, false);
    }
    if (state.percent !== this.percentTarget || settle) {
      this.percentTarget = state.percent;
      if (state.percent === null) this.percentGlide.to(0, false);
      else this.percentGlide.to(state.percent, animate);
    }
    if (state.bytes !== this.bytesTarget || settle) {
      this.bytesTarget = state.bytes;
      if (state.bytes === null) this.bytesGlide.to(0, false);
      else this.bytesGlide.to(state.bytes, animate);
    }
    this.lastReducedMotion = still;
    this.paint();
  }
}
