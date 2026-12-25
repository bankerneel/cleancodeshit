// The review screen: space map, category list and flush bin. The class
// owns only its own DOM (built once in index.html) and talks back through
// callbacks keyed by item id, so the Desktop class stays the one owner of
// scan data and selection. Rendering is split so a hover only restyles
// strokes, captions and row highlights, while a selection or zoom change
// rebuilds the slices and refreshes the recycled list rows.
import { VirtualList } from "./virtual-list.ts";
import type { RowView } from "./virtual-list.ts";
import {
  DARK_GREYS, LIGHT_GREYS, buildSegments, captionFor, childOwner, shortenMiddle,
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
  bowl: HTMLElement;
  bowlCount: HTMLElement;
  binHint: HTMLElement;
  binTotal: HTMLElement;
  chipsEl: HTMLElement;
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
  sideSubOverride?: string | null;
  // Keep the list scroll position when new scan rows arrive.
  preserveScroll?: boolean;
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
  chips: { id: string; label: string; bytes: number }[];
  more: number;
}

export function binSelection(
  groups: readonly ReviewGroup[], selectedIds: ReadonlySet<string>, limit = 4,
): BinSelection {
  const chosen: BinSelection["chips"] = [];
  let bytes = 0;
  for (const group of groups) {
    for (const item of group.items) {
      if (!selectedIds.has(item.id)) continue;
      chosen.push({ id: item.id, label: item.label, bytes: item.bytes });
      bytes += item.bytes;
    }
  }
  chosen.sort((a, b) => b.bytes - a.bytes || a.id.localeCompare(b.id));
  return {
    count: chosen.length,
    bytes,
    chips: chosen.slice(0, limit),
    more: Math.max(0, chosen.length - limit),
  };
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

export class ReviewScreen {
  readonly list: VirtualList<ReviewScreenRow>;
  private state: ReviewRenderState | null = null;
  private hoverKey: string | null = null;
  private readonly pathRefs = new Map<string, Element>();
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
    this.list = new VirtualList<ReviewScreenRow>(els.listViewport, () => this.createRow(), 34);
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
      focusNode(this.pathRefs.get(`c:${previous}`));
    });
    if (typeof ResizeObserver !== "undefined") {
      new ResizeObserver(() => this.fitChart()).observe(els.chartBox);
    }
    this.fitChart();
  }

  // The chart is the largest square that fits the space left for it,
  // clamped to the sizes the design allows.
  private fitChart(): void {
    const box = this.els.chartBox;
    const fit = Math.min(box.clientWidth, box.clientHeight);
    if (fit <= 0) return;
    const size = Math.min(760, Math.max(300, fit));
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
    const active = document.activeElement;
    const activeKey = active instanceof Element
      ? active.getAttribute("data-slice-key")
      : null;
    const chartGroups = state.chartGroups ?? state.groups;
    const segments = buildSegments(chartGroups, state.selectedIds, state.focusCategory, state.dark);
    this.pathRefs.clear();
    const paths: Element[] = [];
    for (const segment of segments) {
      const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
      path.setAttribute("d", segment.d);
      path.setAttribute("fill", segment.fill);
      const draining = segment.itemId !== null && (state.drainingIds?.has(segment.itemId) ?? false);
      const kindClass = segment.kind === "child" ? "slice-path slice-child" : "slice-path";
      path.setAttribute("class", draining
        ? `${kindClass} draining${state.reducedMotion ? " fading" : ""}`
        : kindClass);
      if (segment.kind === "child") {
        // A folder arc is part of its cache: hover names it, a click acts on
        // the whole cache. It is not a tab stop and screen readers skip it;
        // the cache slice describes its largest folders instead.
        path.setAttribute("aria-hidden", "true");
        path.setAttribute("data-slice-key", segment.key);
        path.setAttribute("data-category-id", segment.categoryId);
        path.setAttribute("data-child-of", segment.itemId ?? "");
        path.addEventListener("click", () => this.activate(segment));
        path.addEventListener("mouseenter", () => this.hover(segment.key));
        path.addEventListener("mouseleave", () => this.hover(null));
        this.pathRefs.set(segment.key, path);
        paths.push(path);
        continue;
      }
      path.setAttribute("tabindex", "0");
      path.setAttribute("role", "button");
      path.setAttribute("data-slice-key", segment.key);
      path.setAttribute("data-category-id", segment.categoryId);
      if (segment.itemId) path.setAttribute("data-item-id", segment.itemId);
      const item = segment.itemId ? this.findItem(segment.itemId) : undefined;
      if (item) {
        path.setAttribute("data-cleanable", String(item.cleanable));
        if (item.danger) path.setAttribute("data-danger", "true");
      }
      path.setAttribute("aria-label", this.sliceLabel(segment, state));
      path.addEventListener("click", () => this.activate(segment));
      path.addEventListener("mouseenter", () => this.hover(segment.key));
      path.addEventListener("mouseleave", () => this.hover(null));
      path.addEventListener("focus", () => this.hover(segment.key));
      path.addEventListener("blur", () => {
        if (this.hoverKey === segment.key) this.hover(null);
      });
      path.addEventListener("keydown", event => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        this.activate(segment);
      });
      this.pathRefs.set(segment.key, path);
      paths.push(path);
    }
    this.els.svg.replaceChildren(...paths);
    if (activeKey) focusNode(this.pathRefs.get(activeKey));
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
      ? `${item.label}, ${formatByteSize(item.bytes)}, in the flush bin. Click to take it out.${folders}`
      : `${item.label}, ${formatByteSize(item.bytes)}, not selected. Click to put it in the flush bin.${folders}`;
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
    for (const [pathKey, path] of this.pathRefs) path.classList.toggle("hl", pathKey === key);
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
    this.els.sideTitle.textContent = focused ? focused.name : "All caches";
    const shownFound = focused ? focused.found : state.totals.found;
    const shownCleanable = focused ? focused.canBeFreed : state.totals.canBeFreed;
    const shownRisky = focused
      ? state.totals.byCategory.find(part => part.category === focused.categoryId)?.risky ?? 0
      : state.totals.risky;
    this.els.sideSize.textContent = formatByteSize(shownFound);
    const parts: string[] = [];
    if (shownCleanable > 0) parts.push(`${formatByteSize(shownCleanable)} can be cleaned`);
    if (shownFound - shownCleanable > 0) {
      parts.push(`${formatByteSize(shownFound - shownCleanable)} not yet`);
    }
    let sub = parts.join(", ");
    if (shownRisky > 0) {
      sub += `${sub ? ". " : ""}${formatByteSize(shownRisky)} of it is risky, so pick those yourself.`;
    }
    this.els.sideSub.textContent = state.sideSubOverride ?? (sub || "Nothing was found");
    this.els.dialSafe.disabled = state.dialDisabled === true;
    this.els.dialAll.disabled = state.dialDisabled === true;
    this.els.dialSafeSize.textContent = formatByteSize(state.totals.safePreset);
    this.els.dialAllSize.textContent = formatByteSize(state.totals.allPreset);
    this.els.dialSafe.setAttribute("aria-pressed", String(state.safeOn));
    this.els.dialAll.setAttribute("aria-pressed", String(state.allOn));
    this.els.dialSafe.classList.toggle("on", state.safeOn);
    this.els.dialAll.classList.toggle("on", state.allOn);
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
    this.els.bowlCount.textContent = String(bin.count);
    this.els.bowl.classList.toggle("filled", bin.count > 0);
    this.els.binTotal.textContent = formatByteSize(bin.bytes);
    this.els.binHint.textContent = state.liveNote
      || (bin.count
        ? "Drag more in, or click a chip to take it out"
        : "Drag caches here, or tick them in the list");
    const chips: HTMLElement[] = bin.chips.map(chip => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "chip";
      button.setAttribute("aria-label", `Take ${chip.label} out of the bin`);
      const name = document.createElement("span");
      name.textContent = chip.label;
      const size = document.createElement("span");
      size.className = "num chip-size";
      size.textContent = formatByteSize(chip.bytes);
      const cross = document.createElement("span");
      cross.setAttribute("aria-hidden", "true");
      cross.textContent = "×";
      button.append(name, size, cross);
      button.addEventListener("click", () => this.callbacks.onToggleItem(chip.id, false));
      return button;
    });
    const more = document.createElement("span");
    more.className = "chip-more num";
    chips.push(more);
    this.els.chipsEl.replaceChildren(...chips);
    const chipButtons = chips.slice(0, -1);
    const remaining = bin.count - chipButtons.length;
    if (remaining > 0) {
      more.textContent = `+${remaining} more`;
    } else {
      more.remove();
    }
    // The chip box has room for two rows. With long names the last chip
    // (or the "+N more" label) could fall into the hidden third row, so
    // on the next frame drop chips from the end until all shown fits.
    const fitChips = () => {
      if (!chipButtons[0]?.isConnected) return;
      const boxEl = this.els.chipsEl as Element & {
        getBoundingClientRect?: () => DOMRect;
      };
      if (typeof boxEl.getBoundingClientRect !== "function") return;
      const box = boxEl.getBoundingClientRect();
      while (chipButtons.length > 1) {
        const overflow = [...chipButtons, more].some(el => {
          const rect = (el as Element & { getBoundingClientRect?: () => DOMRect })
            .getBoundingClientRect?.();
          return rect !== undefined && rect.bottom > box.bottom + 1;
        });
        if (!overflow) break;
        chipButtons.pop()?.remove();
      }
      const left = bin.count - chipButtons.filter(el => el.isConnected).length;
      if (left > 0) more.textContent = `+${left} more`;
    };
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(fitChips);
    else fitChips();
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
    const dot = document.createElement("span");
    dot.className = "rv-dot";
    const catName = document.createElement("span");
    catName.className = "rv-cat-name";
    const catSize = document.createElement("span");
    catSize.className = "num rv-cat-size";
    header.append(dot, catName, catSize);

    const itemWrap = document.createElement("div");
    itemWrap.className = "rv-item";
    const checkLabel = document.createElement("label");
    checkLabel.className = "rv-check";
    const box = document.createElement("input");
    box.type = "checkbox";
    const itemName = document.createElement("span");
    itemName.className = "rv-name";
    checkLabel.append(box, itemName);
    const caution = document.createElement("span");
    caution.className = "rv-caution";
    caution.textContent = "Caution";
    const hatch = document.createElement("span");
    hatch.className = "rv-hatch";
    const blockedName = document.createElement("span");
    blockedName.className = "rv-name rv-blocked-name";
    const status = document.createElement("span");
    status.className = "rv-status";
    status.hidden = true;
    const size = document.createElement("span");
    size.className = "num rv-size";
    itemWrap.append(checkLabel, caution, hatch, blockedName, status, size);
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
          const greys = state?.dark ? DARK_GREYS : LIGHT_GREYS;
          dot.style.background = greys[row.group.index % greys.length];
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
        caution.hidden = !(item.cleanable && item.caution) || !!statusText;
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
