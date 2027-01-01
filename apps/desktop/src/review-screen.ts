// The review screen: space map, category list and flush bin. The class
// owns only its own DOM (built once in index.html) and talks back through
// callbacks keyed by item id, so the Desktop class stays the one owner of
// scan data and selection. Rendering is split so a hover only restyles
// strokes, captions and row highlights, while a selection or zoom change
// updates the slices and refreshes the recycled list rows.
import { HATCH_IDS, categoryIcon, colorOf, hatchId, lookOf } from "./category-look.ts";
import { Tween, easeInOut } from "./motion.ts";
import { backToFront, basePlate, faceDepth, project, sliceHeight, topPath, wallPath } from "./relief.ts";
import { VirtualList } from "./virtual-list.ts";
import type { RowView } from "./virtual-list.ts";
import {
  BACKGROUND, RINGS, arcPath, mixHex, buildSegments, captionFor, childOwner, groupSize, itemSize,
  reasonWithFolder, shortFolder, shortenMiddle,
} from "./space-map.ts";
import type { ReviewGroup, ReviewGroupItem, SliceSegment } from "./space-map.ts";
import { fitDialText } from "./stage.ts";
import { formatByteSize } from "./totals.ts";
import type { ReviewTotals } from "./totals.ts";

export interface ReviewElements {
  root: HTMLElement;
  svg: Element;
  chartBox: HTMLElement;
  spaceMap: HTMLElement;
  crumbAll: HTMLButtonElement;
  crumbCurrent: HTMLElement;
  capName: HTMLElement;
  capSize: HTMLElement;
  capDetail: HTMLElement;
  sideTitle: HTMLElement;
  sideSize: HTMLElement;
  sideSub: HTMLElement;
  listViewport: HTMLElement;
  binEl: HTMLElement;
  binCount: HTMLElement;
  binNote: HTMLElement;
  binTotal: HTMLElement;
  // Where the hatch patterns live, one per kind of cache.
  defs: Element;
  flushBtn: HTMLButtonElement;
  dialSafe: HTMLButtonElement;
  dialAll: HTMLButtonElement;
  dialSafeSize: HTMLElement;
  dialAllSize: HTMLElement;
}

export interface ReviewCallbacks {
  onToggleItem: (id: string, checked: boolean) => void;
  onPreset: (preset: "safe" | "all") => void;
  onZoom: (categoryId: string | null) => void;
  onHover: (key: string | null) => void;
  onFlush: (event?: MouseEvent) => void;
}

export interface ReviewRenderState {
  groups: ReviewGroup[];
  totals: ReviewTotals;
  selectedIds: ReadonlySet<string>;
  focusCategory: string | null;
  hoverKey: string | null;
  dark: boolean;
  safeOn: boolean;
  allOn: boolean;
  flushDisabled: boolean;
  liveNote: string;
  // True while the ready step countdown runs. Escape then belongs to
  // the countdown first, not to zooming the chart back out.
  countdownActive?: boolean;
  // The dial presets only work in review. Disabled in every other state.
  dialDisabled?: boolean;
  // False while scanning, stopped or cleaning: rows inform, never toggle.
  interactiveList?: boolean;
  // Plain status per item while cleaning. Present rows show it in place
  // of a checkbox.
  rowStatus?: ReadonlyMap<string, string>;
  // Items whose slices are draining into the centre right now.
  drainingIds?: ReadonlySet<string>;
  // Reduced motion or simple rendering: draining slices fade, no spiral.
  reducedMotion?: boolean;
  // Chart-only groups. The list always reads groups, so a huge scan can
  // keep its list live while the chart waits for the finished scan.
  chartGroups?: ReviewGroup[];
  // Caption words for states with no hover meaning of their own. A hover
  // still wins while this is set.
  captionOverride?: { name: string; size: string; detail: string } | null;
  // Heading of the right pane for states that are not a result to pick from.
  headOverride?: { title: string; amount: string; line: string } | null;
  // False while nothing can be picked yet, so the map shows plain colors.
  showPicked?: boolean;
  scanning?: boolean;
  // Callers without a phase or map setting keep the flat preview.
  flatMap?: boolean;
  // Live scans start with nothing picked, the sample starts with Safe.
  live?: boolean;
  // Keep the list scroll position when new scan rows arrive.
  preserveScroll?: boolean;
}

interface HeadingInput {
  found: number;
  canBeFreed: number;
  safePreset: number;
  allPreset: number;
  risky: number;
  picked: number;
  safeOn: boolean;
  live: boolean;
  focusedName: string | null;
}

export function resultHeading(input: HeadingInput): { title: string; amount: string; line: string } {
  const { found, canBeFreed, safePreset, allPreset, risky, picked, safeOn, live, focusedName } = input;
  const blocked = canBeFreed === 0;
  const title = focusedName ?? (blocked ? "Nothing can be cleaned yet" : "You can free");
  const amount = focusedName !== null ? (found ? formatByteSize(found) : "") : blocked ? "" : formatByteSize(canBeFreed);
  let line: string;
  if (blocked) {
    line = `${found ? `${formatByteSize(found)} was found` : "Nothing was measured"}. Point at a row to see why.`;
  } else if (safePreset > 0 && safeOn) {
    line = `The ${formatByteSize(safePreset)} that is safe to clear is already picked.`;
  } else if (picked > 0) {
    line = `${formatByteSize(picked)} picked.`;
  } else if (safePreset > 0) {
    line = live ? `${formatByteSize(safePreset)} of it is safe. Press SAFE to pick it.` : "Nothing is picked.";
  } else if (allPreset === 0 && risky > 0) {
    line = "All of it is risky, so nothing is picked. Tick what you want gone.";
  } else {
    line = "Nothing here is plainly safe, so nothing is picked yet.";
  }
  // The amount counts items that ALL never picks, so say what makes the difference.
  if (allPreset > 0 && risky > 0) line += ` ALL leaves out ${formatByteSize(risky)} that you pick by hand.`;
  return { title, amount, line };
}

export type ReviewScreenRow =
  | { kind: "category"; group: ReviewGroup }
  | { kind: "item"; group: ReviewGroup; item: ReviewGroup["items"][number] };

export function buildScreenRows(
  groups: readonly ReviewGroup[], focusCategory: string | null,
): ReviewScreenRow[] {
  const shown = focusCategory ? groups.filter(group => group.categoryId === focusCategory) : groups;
  const rows: ReviewScreenRow[] = [];
  for (const group of shown) {
    // Zoomed in, the pane title already names the category, so its
    // header row would only repeat it.
    if (!focusCategory) rows.push({ kind: "category", group });
    for (const item of group.items) rows.push({ kind: "item", group, item });
  }
  return rows;
}

export interface BinSelection {
  count: number;
  bytes: number;
}

export function binSelection(
  groups: readonly ReviewGroup[], selectedIds: ReadonlySet<string>,
): BinSelection {
  const bin: BinSelection = { count: 0, bytes: 0 };
  for (const group of groups) {
    for (const item of group.items) {
      if (!selectedIds.has(item.id)) continue;
      bin.count++;
      bin.bytes += item.bytes;
    }
  }
  return bin;
}

/**
 * Words for a screen reader about the folders inside a cache. The child
 * arcs are not tab stops, so the cache slice says what they show. Long
 * names are shortened in the middle here; the caption shows them whole.
 */
export function childrenDescription(item: ReviewGroupItem, limit = 3): string {
  const children = (item.children ?? []).filter(child => child.bytes > 0).slice(0, limit);
  if (!children.length) return "";
  const parts = children.map(child => `${shortenMiddle(child.name)}, ${formatByteSize(child.bytes)}`);
  return ` Largest folders: ${parts.join("; ")}.`;
}

function focusNode(node: Element | undefined): void {
  const focusable = node as { focus?: (options?: { preventScroll?: boolean }) => void } | undefined;
  focusable?.focus?.({ preventScroll: true });
}

const SVG_NS = "http://www.w3.org/2000/svg";

function hatchPatterns(dark: boolean): SVGPatternElement[] {
  const background = dark ? BACKGROUND.dark : BACKGROUND.light;
  const rect = (width: string, fill: string) => {
    const node = document.createElementNS(SVG_NS, "rect");
    node.setAttribute("width", width);
    node.setAttribute("height", "9");
    node.setAttribute("fill", fill);
    return node;
  };
  return HATCH_IDS.flatMap(id => [false, true].map(danger => {
    const color = colorOf(id, dark);
    const pattern = document.createElementNS(SVG_NS, "pattern");
    pattern.setAttribute("id", hatchId(id, danger));
    pattern.setAttribute("width", "9");
    pattern.setAttribute("height", "9");
    pattern.setAttribute("patternUnits", "userSpaceOnUse");
    pattern.setAttribute("patternTransform", "rotate(45)");
    pattern.append(rect("9", mixHex(color, background, 0.82)),
      rect("4", danger ? "#c62828" : mixHex(color, background, 0.45)));
    return pattern;
  }));
}

type Angles = Pick<SliceSegment, "a0" | "a1">;

interface DrawnSlice {
  path: SVGPathElement;
  icon?: SVGSVGElement;
  segment: SliceSegment;
  draining: boolean;
  from: Angles;
  shown: Angles;
  relief?: ReliefSlice;
}

interface ReliefSlice {
  node: SVGGElement;
  wall: SVGPathElement;
  top: SVGPathElement;
  height: number;
  from: number;
  target: number;
  heightAt: number;
  geometry?: Angles & { r0: number; r1: number; height: number };
  depth?: number;
}

function setAttr(node: Element, name: string, value: string): void {
  if (node.getAttribute(name) !== value) node.setAttribute(name, value);
}

const HEIGHT_MS = 220;
const ANGLE_MS = 320;

function interpolate(from: number, to: number, x: number): number {
  return x === 1 ? to : from + (to - from) * x;
}

function sliceAngles(slice: DrawnSlice, x: number): Angles {
  const { from, segment } = slice;
  return x === 1 ? segment : {
    a0: interpolate(from.a0, segment.a0, x),
    a1: interpolate(from.a1, segment.a1, x),
  };
}

function positionIcon(icon: SVGSVGElement, { a0, a1 }: Angles, height = 0, k = 0): void {
  const radius = (RINGS.category[0] + RINGS.category[1]) / 2;
  setAttr(icon, "visibility", a1 - a0 > 13 ? "visible" : "hidden");
  // WebKit ignores a transform on an inner svg, so the icon moves by x and y.
  const [x, y] = project(radius, (a0 + a1) / 2, height, k).split(" ").map(Number);
  setAttr(icon, "x", (x - 11).toFixed(2));
  setAttr(icon, "y", (y - 11).toFixed(2));
}

function drawSlice(slice: DrawnSlice, x: number, zoomed: boolean): void {
  const { segment, path, icon } = slice;
  const { a0, a1 } = slice.shown = sliceAngles(slice, x);
  const ring = zoomed && segment.kind === "item" ? RINGS.zoomedItem : RINGS[segment.kind];
  setAttr(path, "d", x === 1 ? segment.d : arcPath(a0, a1, ring[0], ring[1]));
  if (icon) positionIcon(icon, slice.shown);
}

export class ReviewScreen {
  readonly list: VirtualList<ReviewScreenRow>;
  private state: ReviewRenderState | null = null;
  private hoverKey: string | null = null;
  private readonly slices = new Map<string, DrawnSlice>();
  private readonly tween = new Tween();
  private relief?: { node: SVGGElement; plate: SVGEllipseElement };
  private scanFlat = false;
  private anglesAt = 0;
  private readonly patterns = new Map<boolean, SVGPatternElement[]>();
  private hatchTheme?: boolean;
  private litSlice: string | null = null;
  private readonly rowNodes = new Map<string, HTMLElement>();
  private rowSignature = "";
  // Items by id for the groups on screen, rebuilt when the groups change.
  private readonly itemIndex = new Map<string, ReviewGroupItem>();
  private indexedGroups: readonly ReviewGroup[] | undefined;
  private readonly els: ReviewElements;
  private readonly callbacks: ReviewCallbacks;

  // Plain fields, not parameter properties, so Node can strip the types.
  constructor(els: ReviewElements, callbacks: ReviewCallbacks) {
    this.els = els;
    this.callbacks = callbacks;
    this.list = new VirtualList<ReviewScreenRow>(els.listViewport, () => this.createRow(), 38);
    els.dialSafe.addEventListener("click", () => callbacks.onPreset("safe"));
    els.dialAll.addEventListener("click", () => callbacks.onPreset("all"));
    els.flushBtn.addEventListener("click", event => callbacks.onFlush(event));
    els.crumbAll.addEventListener("click", () => callbacks.onZoom(null));
    els.binEl.addEventListener("dragover", event => {
      event.preventDefault();
      els.binEl.classList.add("over");
    });
    els.binEl.addEventListener("dragleave", event => {
      const related = (event as DragEvent).relatedTarget as Node | null;
      if (!related || !els.binEl.contains(related)) els.binEl.classList.remove("over");
    });
    els.binEl.addEventListener("drop", event => {
      event.preventDefault();
      els.binEl.classList.remove("over");
      const transfer = (event as DragEvent).dataTransfer;
      const id = transfer?.getData("text/plain") ?? "";
      if (id && this.state?.interactiveList !== false && this.findItem(id)?.cleanable) {
        callbacks.onToggleItem(id, true);
      }
    });
    els.root.addEventListener("keydown", event => {
      if (event.key !== "Escape" || event.repeat || this.state?.countdownActive) return;
      if (!this.state?.focusCategory) return;
      const previous = this.state.focusCategory;
      callbacks.onZoom(null);
      focusNode(this.slices.get(`c:${previous}`)?.path);
    });
    if (typeof ResizeObserver !== "undefined") {
      new ResizeObserver(() => this.fitChart()).observe(els.chartBox);
    }
    this.fitChart();
  }

  // The chart is the largest square that fits the space left for it,
  // clamped to the sizes the design allows.
  fitChart(): void {
    const box = this.els.chartBox;
    const fit = Math.min(box.clientWidth, box.clientHeight);
    if (fit <= 0) return;
    const size = Math.min(760, Math.max(220, fit));
    this.els.spaceMap.style.width = `${size}px`;
    this.els.spaceMap.style.height = `${size}px`;
  }

  // Every slice looks its item up while the chart is drawn, so a walk
  // over the groups would cost the square of the item count.
  private findItem(id: string): ReviewGroupItem | undefined {
    const groups = this.state?.groups;
    if (groups !== this.indexedGroups) {
      this.indexedGroups = groups;
      this.itemIndex.clear();
      for (const group of groups ?? []) {
        for (const item of group.items) this.itemIndex.set(item.id, item);
      }
    }
    return this.itemIndex.get(id);
  }

  render(state: ReviewRenderState, settle = false): void {
    const scan = state.scanning || this.state?.scanning;
    if ((state.scanning && !this.state?.scanning) || (!scan && state.flatMap !== this.state?.flatMap)) {
      this.scanFlat = false;
    }
    this.state = state;
    this.hoverKey = state.hoverKey;
    this.renderChart(state, !!scan, settle);
    this.renderTexts(state);
    if (!document.hidden && !this.els.listViewport.hidden) this.renderRows(state);
    this.renderBin(state);
    this.renderCaption(state);
    this.setHover(state.hoverKey);
  }

  private renderChart(state: ReviewRenderState, scan: boolean, settle: boolean): void {
    if (this.hatchTheme !== state.dark) {
      const patterns = this.patterns.get(state.dark) ?? hatchPatterns(state.dark);
      this.patterns.set(state.dark, patterns);
      this.els.defs.replaceChildren(...patterns);
      this.hatchTheme = state.dark;
    }
    const groups = state.chartGroups ?? state.groups;
    const selected = state.showPicked === false ? null : state.selectedIds;
    const segments = buildSegments(groups, selected, state.focusCategory, state.dark);
    const showIcons = groups.reduce((sum, group) => sum + group.items.length, 0) <= 200;
    const animate = !settle && !state.reducedMotion && !document.hidden && segments.length <= 600;
    const small = groups === state.groups ? showIcons
      : state.groups.reduce((sum, group) => sum + group.items.length, 0) <= 200;
    const flat = state.flatMap ?? (state.showPicked === undefined);
    const wasRaised = !!this.relief;
    const slices = segments.filter(segment => segment.kind !== "rim").length;
    const fits = small && slices <= (wasRaised && !scan ? 600 : 300);
    // A scan can fall back once as it grows. Keep that choice at the handoff.
    if (scan && !fits) this.scanFlat = true;
    const raised = !this.scanFlat && !flat && fits && slices > 0 && (wasRaised || !state.rowStatus);
    if (raised !== wasRaised) this.setRelief(raised);
    const keys = new Set(segments.map(segment => segment.key));
    let changed = raised !== wasRaised;
    // Where the last slice of each kind ends on screen right now.
    const ends: Partial<Record<SliceSegment["kind"], number>> = {};
    for (const [key, slice] of this.slices) {
      if (keys.has(key)) continue;
      slice.path.remove();
      slice.icon?.remove();
      slice.relief?.node.remove();
      this.slices.delete(key);
      changed = true;
    }
    for (const segment of segments) {
      const { key, kind, categoryId, itemId } = segment;
      const draining = itemId !== null && !!state.drainingIds?.has(itemId);
      let slice = this.slices.get(key);
      if (!slice) {
        const path = this.createPath(segment);
        const start = this.startAngles(segment, ends[kind] ?? 0);
        slice = { path, segment, draining, from: start, shown: start };
        this.slices.set(key, slice);
        changed = true;
      }
      ends[kind] = slice.shown.a1;
      const previous = slice.segment;
      if (previous.a0 !== segment.a0 || previous.a1 !== segment.a1
        || previous.d !== segment.d || slice.draining !== draining) changed = true;
      slice.segment = segment;
      slice.draining = draining;
      const { path } = slice;
      setAttr(path, "fill", segment.fill);
      const extra = kind === "child" || kind === "rim" ? ` slice-${kind}` : "";
      const drain = draining ? ` draining${animate ? "" : " fading"}` : "";
      setAttr(path, "class", `slice-path${extra}${drain}`);
      setAttr(path, "data-category-id", categoryId);
      if (kind === "item" || kind === "category") {
        const item = itemId ? this.findItem(itemId) : undefined;
        if (item) setAttr(path, "data-cleanable", String(item.cleanable));
        if (item?.danger) setAttr(path, "data-danger", "true");
        else path.removeAttribute("data-danger");
        setAttr(path, "aria-label", this.sliceLabel(segment, state));
        setAttr(path, "tabindex", state.interactiveList === false ? "-1" : "0");
      }
      if (showIcons && kind === "category" && segment.a1 - segment.a0 > 13) {
        if (!slice.icon) {
          const icon = categoryIcon(categoryId);
          icon.setAttribute("class", "slice-icon");
          icon.setAttribute("width", "22");
          icon.setAttribute("height", "22");
          slice.icon = icon;
          positionIcon(icon, slice.shown, slice.relief?.height, raised ? 1 : 0);
        }
      } else if (slice.icon) {
        slice.icon.remove();
        slice.icon = undefined;
      }
    }

    this.placeSlices(segments);
    if (raised) {
      this.renderRelief(segments, state, changed, animate);
      return;
    }

    // A label or fill update must not restart a glide already in flight.
    if (!changed && animate) return;
    const moving: DrawnSlice[] = [];
    for (const slice of this.slices.values()) {
      const { shown, segment } = slice;
      if (animate && !slice.draining && (shown.a0 !== segment.a0 || shown.a1 !== segment.a1)) {
        slice.from = shown;
        moving.push(slice);
      } else {
        drawSlice(slice, 1, !!state.focusCategory);
      }
    }
    const draw = (x: number) => {
      for (const slice of moving) drawSlice(slice, x, !!state.focusCategory);
    };
    if (moving.length && typeof requestAnimationFrame === "function") draw(0);
    this.tween.run(moving.length ? ANGLE_MS : 0, draw);
  }

  private setRelief(raised: boolean): void {
    const { svg, spaceMap } = this.els;
    if (!raised) {
      this.relief?.node.remove();
      this.relief = undefined;
      for (const slice of this.slices.values()) slice.relief = undefined;
      svg.classList.remove("is-raised");
      spaceMap.removeAttribute("data-relief");
      return;
    }
    const node = document.createElementNS(SVG_NS, "g");
    const side = document.createElementNS(SVG_NS, "path");
    const plate = document.createElementNS(SVG_NS, "ellipse");
    node.setAttribute("class", "relief");
    node.setAttribute("aria-hidden", "true");
    side.setAttribute("class", "relief__side");
    plate.setAttribute("class", "relief__plate");
    plate.setAttribute("rx", "300");
    const base = basePlate(1);
    side.setAttribute("d", base.side);
    plate.setAttribute("ry", base.radius);
    node.append(side, plate);
    svg.insertBefore(node, svg.firstElementChild);
    svg.classList.add("is-raised");
    spaceMap.setAttribute("data-relief", "");
    this.relief = { node, plate };
  }

  private renderRelief(
    segments: SliceSegment[], state: ReviewRenderState, anglesChanged: boolean, animate: boolean,
  ): void {
    animate &&= typeof requestAnimationFrame === "function";
    const now = performance.now();
    const { node, plate } = this.relief!;
    const slices = segments.map(segment => this.slices.get(segment.key)!);
    const outerSlices = new Map<string, DrawnSlice>();
    let end = now;
    let heightsChanged = false;
    if (anglesChanged) {
      this.anglesAt = now;
      for (const slice of slices) slice.from = slice.shown;
    }

    for (const slice of slices) {
      const { segment, draining } = slice;
      if (segment.kind === "child" && segment.itemId) outerSlices.set(segment.itemId, slice);
      if (!draining && (slice.from.a0 !== segment.a0 || slice.from.a1 !== segment.a1)) {
        end = Math.max(end, this.anglesAt + ANGLE_MS);
      }
      const target = sliceHeight(segment);
      if (!slice.relief) {
        const face = document.createElementNS(SVG_NS, "g");
        const wall = document.createElementNS(SVG_NS, "path");
        const top = document.createElementNS(SVG_NS, "path");
        top.setAttribute("class", "relief__top");
        face.append(wall, top);
        const key = segment.kind === "rim" ? segment.itemId : segment.key;
        face.addEventListener("click", () => this.activate(segment));
        face.addEventListener("mouseenter", () => this.hover(key));
        face.addEventListener("mouseleave", () => this.hover(null));
        const height = animate && state.scanning ? 0 : target;
        slice.relief = { node: face, wall, top, height, from: height, target, heightAt: now };
      }
      const face = slice.relief;
      if (face.target !== target) {
        face.from = face.height;
        face.target = target;
        face.heightAt = now;
        heightsChanged = true;
      }
      if (face.height !== target && !draining) end = Math.max(end, face.heightAt + HEIGHT_MS);
      const hatch = segment.tone === "hatch" || segment.tone === "hatch-danger";
      setAttr(face.wall, "fill", mixHex(hatch ? colorOf(segment.categoryId, state.dark) : segment.fill,
        "#000000", hatch ? 0.42 : 0.38));
      setAttr(face.top, "fill", segment.fill);
      const drain = draining ? ` draining${state.reducedMotion ? " fading" : ""}` : "";
      setAttr(face.node, "class", `relief__slice${drain}`);
    }

    // Color and labels can change without disturbing the frame already queued.
    if (animate && this.tween.running && !anglesChanged && !heightsChanged) return;
    const draw = (at: number | null) => {
      const angleProgress = at === null ? 0 : animate ? easeInOut((at - this.anglesAt) / ANGLE_MS) : 1;
      for (const slice of slices) {
        const face = slice.relief!;
        if (at !== null || slice.draining) {
          const { from, segment } = slice;
          if (from.a0 !== segment.a0 || from.a1 !== segment.a1) {
            slice.shown = sliceAngles(slice, slice.draining ? 1 : angleProgress);
            if (slice.shown === segment) slice.from = segment;
          }
          if (face.height !== face.target) {
            face.height = interpolate(face.from, face.target, slice.draining || !animate ? 1
              : easeInOut(((at ?? now) - face.heightAt) / HEIGHT_MS));
          }
        }
      }

      let orderChanged = false;
      for (const { segment, shown, path, icon, relief } of slices) {
        const face = relief!;
        const rim = segment.kind === "rim";
        const owner = rim ? this.slices.get(segment.itemId ?? "") : undefined;
        const outer = rim ? outerSlices.get(segment.itemId ?? "") : undefined;
        const ring = state.focusCategory && segment.kind === "item" ? RINGS.zoomedItem : RINGS[segment.kind];
        const r1 = rim ? (outer ? RINGS.child[1] : RINGS.item[1]) : ring[1];
        const r0 = rim ? r1 - 5 : ring[0];
        const height = rim ? (outer ?? owner)!.relief!.height + 3 : face.height;
        const { a0, a1 } = shown;
        const last = face.geometry;
        if (last?.a0 !== a0 || last.a1 !== a1 || last.r0 !== r0 || last.r1 !== r1 || last.height !== height) {
          face.geometry = { a0, a1, r0, r1, height };
          const top = topPath(a0, a1, r0, r1, height, 1);
          setAttr(path, "d", top);
          setAttr(face.top, "d", top);
          setAttr(face.wall, "d", wallPath(a0, a1, r0, r1, rim ? 3 : height, 1, rim ? height - 3 : 0));
          if (icon) positionIcon(icon, shown, height, 1);
        }
        // The shorter edge line sorts with the slice it sits on.
        const depth = owner?.relief?.depth ?? (last?.a0 === a0 && last.a1 === a1 ? face.depth : faceDepth(shown));
        if (!last || last.r1 !== r1 || last.height !== height || face.depth !== depth) orderChanged = true;
        face.depth = depth;
      }
      if (!orderChanged) return;
      let next = plate.nextElementSibling;
      const ordered = backToFront(slices.map(({ relief }) => {
        const { node, geometry, depth } = relief!;
        return { ...geometry!, depth, node };
      }));
      for (const face of ordered) {
        if (face.node === next) next = next.nextElementSibling;
        else node.insertBefore(face.node, next);
      }
    };
    const ms = animate ? end - now : 0;
    if (ms > 0) draw(null);
    this.tween.run(ms, x => draw(x === 1 ? end : now + ms * x), x => x);
  }

  // A new cache opens between its neighbours, where it had no width before.
  // Its folders and its edge line fill the part that the cache shows. So the
  // rings stay closed in every frame of a glide.
  private startAngles(segment: SliceSegment, end: number): Angles {
    const owner = segment.kind === "child" || segment.kind === "rim"
      ? this.slices.get(segment.itemId ?? "") : undefined;
    if (!owner) return { a0: end, a1: end };
    const { shown, segment: target } = owner;
    const scale = (shown.a1 - shown.a0) / (target.a1 - target.a0 || 1);
    return {
      a0: shown.a0 + (segment.a0 - target.a0) * scale,
      a1: shown.a0 + (segment.a1 - target.a0) * scale,
    };
  }

  // Tab goes around the map in the order of the slices, also when a scan found
  // them in another order. Only a node in the wrong place moves, because a
  // move takes the focus away. Icons lie above every slice.
  private placeSlices(segments: readonly SliceSegment[]): void {
    const { svg } = this.els;
    const slices = segments.map(({ key }) => this.slices.get(key)!);
    const wanted: Element[] = slices.map(({ path }) => path);
    for (const { icon } of slices) if (icon) wanted.push(icon);
    const active = document.activeElement;
    let next = this.relief ? this.relief.node.nextElementSibling : svg.firstElementChild;
    for (const node of wanted) {
      if (node === next) next = node.nextElementSibling;
      else svg.insertBefore(node, next);
    }
    if (active instanceof Element && active !== document.activeElement && wanted.includes(active)) focusNode(active);
  }

  private createPath(segment: SliceSegment): SVGPathElement {
    const path = document.createElementNS(SVG_NS, "path");
    const { key, kind, itemId } = segment;
    path.setAttribute("data-slice-key", key);
    if (kind === "child" || kind === "rim") path.setAttribute("aria-hidden", "true");
    if (kind === "rim") return path;
    path.addEventListener("click", () => this.activate(segment));
    path.addEventListener("mouseenter", () => this.hover(key));
    path.addEventListener("mouseleave", () => this.hover(null));
    if (kind === "child") {
      path.setAttribute("data-child-of", itemId ?? "");
      return path;
    }
    path.setAttribute("tabindex", "0");
    path.setAttribute("role", "button");
    if (itemId) path.setAttribute("data-item-id", itemId);
    path.addEventListener("focus", () => this.hover(key));
    path.addEventListener("blur", () => {
      if (this.hoverKey === key) this.hover(null);
    });
    path.addEventListener("keydown", event => {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
      // A held key picks once and does not flicker.
      if (!event.repeat) this.activate(segment);
    });
    return path;
  }

  private sliceLabel(segment: SliceSegment, state: ReviewRenderState): string {
    if (segment.kind === "category") {
      const group = state.groups.find(entry => entry.categoryId === segment.categoryId);
      return group
        ? `${group.name}, ${formatByteSize(group.found)}. Click to zoom in.`
        : segment.categoryId;
    }
    const item = this.findItem(segment.itemId ?? "");
    if (!item) return segment.itemId ?? "";
    const folders = childrenDescription(item);
    if (!item.cleanable) {
      return `${item.label}, ${formatByteSize(item.bytes)}, not cleanable yet. ${item.reasonText ? reasonWithFolder(item) : ""}${folders}`;
    }
    return state.showPicked !== false && state.selectedIds.has(item.id)
      ? `${item.label}, ${formatByteSize(item.bytes)}, picked. Click to leave it.${folders}`
      : `${item.label}, ${formatByteSize(item.bytes)}, not picked. Click to pick it.${folders}`;
  }

  private activate(segment: SliceSegment): void {
    if (this.state?.interactiveList === false) return;
    if (segment.kind === "category") {
      this.callbacks.onZoom(segment.categoryId);
      return;
    }
    const item = segment.itemId ? this.findItem(segment.itemId) : undefined;
    if (!item?.cleanable) return;
    this.callbacks.onToggleItem(item.id, !this.state?.selectedIds.has(item.id));
  }

  private hover(key: string | null): void {
    this.setHover(key);
    this.callbacks.onHover(key);
  }

  setHover(key: string | null): void {
    this.hoverKey = key;
    // A folder arc lights its cache's list row: the row is what a click acts on.
    const rowKeyFor = childOwner(key)?.itemId ?? key;
    // Only two slices change, so a sweep over a huge map stays cheap.
    if (this.litSlice !== key) this.slices.get(this.litSlice ?? "")?.path.classList.remove("hl");
    this.litSlice = key;
    this.slices.get(key ?? "")?.path.classList.add("hl");
    for (const [rowKey, node] of this.rowNodes) node.classList.toggle("hl", rowKey === rowKeyFor);
    if (this.state) this.renderCaption({ ...this.state, hoverKey: key });
  }

  private renderCaption(state: ReviewRenderState): void {
    const caption = !state.hoverKey && state.captionOverride
      ? state.captionOverride
      : captionFor(state.hoverKey, state.groups, state.showPicked === false ? null : state.selectedIds, state.focusCategory);
    this.els.capName.textContent = caption.name;
    this.els.capSize.textContent = caption.size;
    this.els.capDetail.textContent = caption.detail;
    this.fitCaption();
  }

  // A long folder name can wrap the name line. The caption then gives its
  // detail line to the name, so its height and the chart's size stay put.
  private fitCaption(): void {
    const caption = this.els.capName.parentElement?.parentElement;
    if (!caption) return;
    caption.classList.remove("is-long");
    const rects = (el: Element) => (el as Element & { getClientRects?: () => DOMRectList })
      .getClientRects?.() ?? [];
    const tops = new Set([...rects(this.els.capName), ...rects(this.els.capSize)]
      .filter(rect => rect.width > 0)
      .map(rect => Math.round(rect.top)));
    if (tops.size > 1) caption.classList.add("is-long");
  }

  private renderTexts(state: ReviewRenderState): void {
    const focused = state.focusCategory
      ? state.groups.find(group => group.categoryId === state.focusCategory)
      : undefined;
    this.els.crumbAll.hidden = !focused;
    this.els.crumbCurrent.textContent = focused ? focused.name : "All caches";
    const totals = focused
      ? state.totals.byCategory.find(part => part.category === focused.categoryId) ?? state.totals
      : state.totals;
    const heading = state.headOverride ?? resultHeading({
      ...totals,
      found: focused?.found ?? totals.found,
      canBeFreed: focused?.canBeFreed ?? totals.canBeFreed,
      picked: totals.inBin,
      safeOn: state.safeOn,
      live: !!state.live,
      focusedName: focused?.name ?? null,
    });
    this.els.sideTitle.textContent = heading.title;
    this.els.sideSize.textContent = heading.amount;
    this.els.sideSub.textContent = heading.line;

    const half = (button: HTMLButtonElement, size: HTMLElement, bytes: number, on: boolean) => {
      const pressed = bytes > 0 && on;
      button.disabled = !!state.dialDisabled || bytes === 0;
      fitDialText(size, bytes ? formatByteSize(bytes) : "None");
      button.setAttribute("aria-pressed", String(pressed));
      button.classList.toggle("on", pressed);
    };
    half(this.els.dialSafe, this.els.dialSafeSize, state.totals.safePreset, state.safeOn);
    half(this.els.dialAll, this.els.dialAllSize, state.totals.allPreset, state.allOn);
  }

  private renderRows(state: ReviewRenderState): void {
    const rows = buildScreenRows(state.groups, state.focusCategory);
    const signature = rows.map(row => row.kind === "category"
      ? `c:${row.group.categoryId}`
      : row.item.id).join("\n");
    if (signature === this.rowSignature) {
      this.list.updateRows(rows);
    } else {
      this.rowSignature = signature;
      this.list.replaceRows(rows, state.preserveScroll === true);
    }
  }

  private renderBin(state: ReviewRenderState): void {
    const bin = binSelection(state.groups, state.selectedIds);
    this.els.binCount.textContent = bin.count
      ? `${bin.count} cache${bin.count === 1 ? "" : "s"} picked`
      : "Nothing picked";
    this.els.binTotal.textContent = formatByteSize(bin.bytes);
    this.els.binNote.textContent = state.liveNote;
    this.els.binNote.hidden = !state.liveNote;
    this.els.flushBtn.disabled = state.flushDisabled;
    this.els.flushBtn.textContent = bin.count
      ? `Flush ${formatByteSize(bin.bytes)}`
      : "The bin is empty";
  }

  private createRow(): RowView<ReviewScreenRow> {
    const node = document.createElement("div");
    node.className = "rv-row";
    node.setAttribute("role", "listitem");

    const header = document.createElement("button");
    header.type = "button";
    header.className = "rv-cat";
    const tile = document.createElement("span");
    const words = document.createElement("span");
    words.className = "rv-words";
    const line = document.createElement("span");
    line.className = "rv-line";
    const catName = document.createElement("span");
    catName.className = "rv-cat-name";
    const catSize = document.createElement("span");
    catSize.className = "num rv-cat-size";
    words.append(catName, line);
    header.append(tile, words, catSize);

    const itemWrap = document.createElement("div");
    itemWrap.className = "rv-item";
    const checkLabel = document.createElement("label");
    checkLabel.className = "rv-check";
    const box = document.createElement("input");
    box.type = "checkbox";
    const itemName = document.createElement("span");
    itemName.className = "rv-name";
    checkLabel.append(box, itemName);
    const tag = document.createElement("span");
    const blocked = document.createElement("span");
    blocked.className = "rv-blocked";
    const reason = document.createElement("span");
    reason.className = "rv-reason";
    const hatch = document.createElement("span");
    hatch.className = "rv-hatch";
    const blockedName = document.createElement("span");
    blockedName.className = "rv-name rv-blocked-name";
    const status = document.createElement("span");
    status.className = "rv-status";
    status.hidden = true;
    const size = document.createElement("span");
    size.className = "num rv-size";
    // The folder is a piece of its own: without room for it the row keeps the
    // reason alone. Screen readers get the whole sentence instead.
    const reasonFolder = document.createElement("span");
    reasonFolder.className = "rv-folder";
    const whyLine = document.createElement("span");
    whyLine.className = "rv-why";
    whyLine.setAttribute("aria-hidden", "true");
    whyLine.append(reason, reasonFolder);
    const whySpoken = document.createElement("span");
    whySpoken.className = "sr-only";
    blocked.append(blockedName, whyLine, whySpoken);
    itemWrap.append(checkLabel, hatch, blocked, tag, status, size);
    node.append(header, itemWrap);

    let current: ReviewScreenRow | undefined;
    let currentKey = "";
    const track = (key: string) => {
      if (currentKey && this.rowNodes.get(currentKey) === node) this.rowNodes.delete(currentKey);
      currentKey = key;
      if (key) this.rowNodes.set(key, node);
      node.classList.toggle("hl", (childOwner(this.hoverKey)?.itemId ?? this.hoverKey) === key);
    };
    header.addEventListener("click", () => {
      if (current?.kind === "category") this.callbacks.onZoom(current.group.categoryId);
    });
    box.addEventListener("change", () => {
      // The row redraws on the next frame, so ask the newest groups.
      if (current?.kind !== "item" || !this.findItem(current.item.id)?.cleanable
        || this.state?.interactiveList === false
        || (current.item.id !== undefined && this.state?.rowStatus?.has(current.item.id))) {
        box.checked = current?.kind === "item" && !!this.state?.selectedIds.has(current.item.id);
        return;
      }
      this.callbacks.onToggleItem(current.item.id, box.checked);
    });
    node.addEventListener("mouseenter", () => {
      if (currentKey) this.hover(currentKey);
    });
    node.addEventListener("mouseleave", () => this.hover(null));
    node.addEventListener("focusin", () => {
      if (currentKey) this.hover(currentKey);
    });
    node.addEventListener("dragstart", event => {
      if (current?.kind !== "item" || !current.item.cleanable) return;
      const transfer = (event as DragEvent).dataTransfer;
      transfer?.setData("text/plain", current.item.id);
      if (transfer) transfer.effectAllowed = "copy";
    });

    return {
      node,
      update: row => {
        current = row;
        const state = this.state;
        if (row.kind === "category") {
          track(`c:${row.group.categoryId}`);
          node.classList.toggle("is-category", true);
          node.classList.toggle("is-blocked", false);
          header.hidden = false;
          itemWrap.hidden = true;
          const look = lookOf(row.group.categoryId);
          tile.className = `rv-tile cat-${look.id}`;
          tile.replaceChildren(categoryIcon(look.id));
          line.textContent = look.line;
          catName.textContent = row.group.name;
          catSize.textContent = groupSize(row.group);
          node.removeAttribute("draggable");
          return;
        }
        const item = row.item;
        const statusText = state?.rowStatus?.get(item.id);
        const interactive = state?.interactiveList !== false && !statusText;
        track(item.id);
        node.classList.toggle("is-category", false);
        node.classList.toggle("is-blocked", !item.cleanable && !statusText);
        header.hidden = true;
        itemWrap.hidden = false;
        if (item.cleanable) {
          box.checked = !!state?.selectedIds.has(item.id);
          itemName.textContent = item.label;
        }
        if (!item.cleanable || statusText) blockedName.textContent = item.label;
        // Cleaning rows name the item plainly and show its status word.
        // Scanning and stopped rows keep the name and hide the box.
        checkLabel.hidden = !item.cleanable || !!statusText;
        box.hidden = !interactive;
        box.disabled = !interactive;
        tag.hidden = !!statusText || !(item.danger || (item.cleanable && item.caution));
        tag.className = item.danger ? "rv-risky" : "rv-caution";
        tag.textContent = tag.hidden ? "" : item.danger ? "Risky" : "Caution";
        blocked.hidden = item.cleanable && !statusText;
        const why = !item.cleanable && !statusText ? item.reasonText : null;
        reason.textContent = why ? item.reasonShort ?? why : "";
        reasonFolder.hidden = !why || !item.reasonFolder;
        reasonFolder.textContent = why && item.reasonFolder ? shortFolder(item.reasonFolder) : "";
        whyLine.hidden = !why;
        whySpoken.textContent = why ? reasonWithFolder(item) : "";
        blocked.classList.toggle("has-why", !!why);
        // The whole sentence, for a row that had to shorten it.
        if (why) blocked.setAttribute("title", reasonWithFolder(item));
        else blocked.removeAttribute("title");
        hatch.hidden = item.cleanable || !!statusText;
        blockedName.hidden = item.cleanable && !statusText;
        status.hidden = !statusText;
        if (statusText) status.textContent = statusText;
        size.textContent = itemSize(item);
        size.classList.toggle("is-muted", !item.cleanable && !statusText);
        node.setAttribute("draggable", String(item.cleanable && interactive));
        (node as HTMLElement).draggable = item.cleanable && interactive;
      },
    };
  }
}
