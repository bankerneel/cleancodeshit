// The stage: the one round button, what stands around it, and its words.
// It only draws the state it is given.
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

export function chipSpot(_index: number): { angle: number; side: "left" | "right" | "bottom" } {
  return { angle: 0, side: "right" };
}

export class Stage {
  private readonly els: StageElements;
  constructor(els: StageElements) { this.els = els; }
  render(state: StageState): void {
    for (const [face, node] of Object.entries(this.els.faces)) node.hidden = face !== state.face;
    this.els.dial.dataset.face = state.face;
    this.els.title.textContent = state.title;
    this.els.text.textContent = state.text;
    this.els.figure.textContent = percentText(state.percent);
    this.els.scanLine.hidden = !state.stopShown;
    this.els.stop.hidden = !state.stopShown;
    this.els.chips.hidden = !state.chips;
  }
}
