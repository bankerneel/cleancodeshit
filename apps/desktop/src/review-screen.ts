// The review screen: space map, category list and flush bin. The class
// owns only its own DOM (built once in index.html) and talks back through
// callbacks keyed by item id, so the Desktop class stays the one owner of
// scan data and selection. Rendering is split so a hover only restyles
// strokes, captions and row highlights, while a selection or zoom change
// updates the slices and refreshes the recycled list rows.
import { HATCH_IDS, categoryIcon, colorOf, hatchId, lookOf } from "./category-look.ts";
import { Tween } from "./motion.ts";
import { VirtualList } from "./virtual-list.ts";
import type { RowView } from "./virtual-list.ts";
import {
  BACKGROUND, RINGS, arcPath, mixHex, polar, buildSegments, captionFor, childOwner, shortenMiddle,
} from "./space-map.ts";
import type { ReviewGroup, ReviewGroupItem, SliceSegment } from "./space-map.ts";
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
  const amount = focusedName !== null ? formatByteSize(found) : blocked ? "" : formatByteSize(canBeFreed);
  let line: string;
  if (blocked) {
    line = `${formatByteSize(found)} was found. Each row says why.`;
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
}

function positionIcon(icon: SVGSVGElement, { a0, a1 }: Angles): void {
  const radius = (RINGS.category[0] + RINGS.category[1]) / 2;
  icon.setAttribute("visibility", a1 - a0 > 13 ? "visible" : "hidden");
  // WebKit ignores a transform on an inner svg, so the icon moves by x and y.
  const [x, y] = polar(radius, (a0 + a1) / 2).split(" ").map(Number);
  icon.setAttribute("x", (x - 11).toFixed(2));
  icon.setAttribute("y", (y - 11).toFixed(2));
}

function drawSlice(slice: DrawnSlice, x: number, zoomed: boolean): void {
  const { segment, from, path, icon } = slice;
  if (x === 1) {
    slice.shown = segment;
    path.setAttribute("d", segment.d);
  } else {
    const a0 = from.a0 + (segment.a0 - from.a0) * x;
    const a1 = from.a1 + (segment.a1 - from.a1) * x;
    const ring = zoomed && segment.kind === "item" ? RINGS.zoomedItem : RINGS[segment.kind];
    slice.shown = { a0, a1 };
    path.setAttribute("d", arcPath(a0, a1, ring[0], ring[1]));
  }
  if (icon) positionIcon(icon, slice.shown);
}

export class ReviewScreen {
  readonly list: VirtualList<ReviewScreenRow>;
  private state: ReviewRenderState | null = null;
  private hoverKey: string | null = null;
  private readonly slices = new Map<string, DrawnSlice>();
  private readonly tween = new Tween();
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

  render(state: ReviewRenderState): void {
    this.state = state;
    this.hoverKey = state.hoverKey;
    this.renderChart(state);
    this.renderTexts(state);
    this.renderRows(state);
    this.renderBin(state);
    this.renderCaption(state);
    this.setHover(state.hoverKey);
  }

  private renderChart(state: ReviewRenderState): void {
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
    const animate = !state.reducedMotion && segments.length <= 600;
    const keys = new Set(segments.map(segment => segment.key));
    let changed = false;
    // Where the last slice of each kind ends on screen right now.
    const ends: Partial<Record<SliceSegment["kind"], number>> = {};
    for (const [key, slice] of this.slices) {
      if (keys.has(key)) continue;
      slice.path.remove();
      slice.icon?.remove();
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
      path.setAttribute("fill", segment.fill);
      const extra = kind === "child" || kind === "rim" ? ` slice-${kind}` : "";
      const drain = draining ? ` draining${state.reducedMotion ? " fading" : ""}` : "";
      path.setAttribute("class", `slice-path${extra}${drain}`);
      path.setAttribute("data-category-id", categoryId);
      if (kind === "item" || kind === "category") {
        const item = itemId ? this.findItem(itemId) : undefined;
        if (item) path.setAttribute("data-cleanable", String(item.cleanable));
        if (item?.danger) path.setAttribute("data-danger", "true");
        else path.removeAttribute("data-danger");
        path.setAttribute("aria-label", this.sliceLabel(segment, state));
        path.setAttribute("tabindex", state.interactiveList === false ? "-1" : "0");
      }
      if (showIcons && kind === "category" && segment.a1 - segment.a0 > 13) {
        if (!slice.icon) {
          const icon = categoryIcon(categoryId);
          icon.setAttribute("class", "slice-icon");
          icon.setAttribute("width", "22");
          icon.setAttribute("height", "22");
          slice.icon = icon;
          positionIcon(icon, slice.shown);
        }
      } else if (slice.icon) {
        slice.icon.remove();
        slice.icon = undefined;
      }
    }

    this.placeSlices(segments);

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
    this.tween.run(moving.length ? 320 : 0, draw);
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
    let next = svg.firstElementChild;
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
      return `${item.label}, ${formatByteSize(item.bytes)}, not cleanable yet. ${item.reasonText ?? ""}${folders}`;
    }
    return state.selectedIds.has(item.id)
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
      : captionFor(state.hoverKey, state.groups, state.selectedIds, state.focusCategory);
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
      size.textContent = bytes ? formatByteSize(bytes) : "None";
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
    blocked.append(blockedName, reason);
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
          catSize.textContent = formatByteSize(row.group.found);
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
        reason.textContent = !item.cleanable && !statusText ? item.reasonText ?? "" : "";
        hatch.hidden = item.cleanable || !!statusText;
        blockedName.hidden = item.cleanable && !statusText;
        status.hidden = !statusText;
        if (statusText) status.textContent = statusText;
        size.textContent = formatByteSize(item.bytes);
        size.classList.toggle("is-muted", !item.cleanable && !statusText);
        node.setAttribute("draggable", String(item.cleanable && interactive));
        (node as HTMLElement).draggable = item.cleanable && interactive;
      },
    };
  }
}
