const defaultRowHeight = 52;
const overscan = 5;

export interface RowView<T> {
  node: HTMLElement;
  setSize?: number;
  // The row and list generation this view was last updated for. A scroll render
  // that changes neither skips the update call entirely.
  bound?: T;
  gen?: number;
  update: (row: T) => void;
}

export class VirtualList<T> {
  private readonly spacer = document.createElement("div");
  private readonly mounted = new Map<number, RowView<T>>();
  private readonly pool: RowView<T>[] = [];
  private rows: readonly T[] = [];
  private frame = 0;
  private first = 0;
  private end = 0;
  private focusIndex = -1;
  private generation = 0;
  private next: HTMLElement | null = null;

  readonly viewport: HTMLElement;
  private readonly createRow: () => RowView<T>;
  private readonly rowHeight: number;

  constructor(viewport: HTMLElement, createRow: () => RowView<T>, rowHeight = defaultRowHeight) {
    this.viewport = viewport;
    this.createRow = createRow;
    this.rowHeight = rowHeight;
    this.spacer.className = "spacer";
    this.spacer.setAttribute("role", "presentation");
    viewport.append(this.spacer);
    viewport.addEventListener("scroll", () => this.invalidate(), { passive: true });
    new ResizeObserver(() => this.invalidate()).observe(viewport);
    viewport.addEventListener("keydown", event => this.navigate(event));
  }

  setRows(rows: readonly T[]): void {
    this.replaceRows(rows, false);
  }

  // Swap the rows without jumping back to the top. Used while a scan is
  // still filling the list in, so the scroll position the person (or the
  // gate) chose survives each new batch.
  replaceRows(rows: readonly T[], preserveScroll: boolean): void {
    this.rows = rows;
    this.generation++;
    this.mounted.forEach(view => this.pool.push(view));
    this.mounted.clear();
    this.spacer.replaceChildren();
    this.spacer.style.height = `${rows.length * this.rowHeight}px`;
    if (!preserveScroll) this.viewport.scrollTop = 0;
    this.invalidate();
  }

  // Take new facts for the same rows in the same order. The mounted rows stay
  // in place, so scroll position and focus survive, and the next render
  // updates every one of them from the new row objects.
  updateRows(rows: readonly T[]): void {
    this.rows = rows;
    this.generation++;
    this.invalidate();
  }

  invalidate(): void {
    if (!this.frame) this.frame = requestAnimationFrame(this.renderFrame);
  }

  private readonly renderFrame = (): void => {
    this.frame = 0;
    this.render();
  };

  get mountedCount(): number {
    return this.mounted.size;
  }

  private readonly recycleOutsideViewport = (view: RowView<T>, index: number): void => {
    if (index >= this.first && index < this.end) return;
    if (index === this.focusIndex) {
      if (index >= this.end) this.next = view.node;
      return;
    }
    view.node.remove();
    this.mounted.delete(index);
    this.pool.push(view);
  };

  private render(): void {
    if (this.viewport.hidden) return;
    const visible = Math.floor(this.viewport.scrollTop / this.rowHeight);
    this.first = Math.max(0, visible - overscan);
    this.end = Math.min(this.rows.length, visible + Math.ceil(this.viewport.clientHeight / this.rowHeight) + overscan + 1);
    // Resolve the focused row once, instead of testing every view with contains().
    this.focusIndex = -1;
    const active = document.activeElement;
    if (active instanceof Element && this.spacer.contains(active)) {
      const host = active.closest<HTMLElement>("[data-index]");
      const index = host ? Number(host.dataset.index) : NaN;
      if (Number.isInteger(index)) this.focusIndex = index;
    }
    this.next = null;
    this.mounted.forEach(this.recycleOutsideViewport);
    // Walk backward so a newly mounted row can use the next row as its insertion point.
    for (let index = this.end - 1; index >= this.first; index--) {
      const row = this.rows[index];
      let view = this.mounted.get(index);
      if (!view) {
        view = this.pool.pop() ?? this.createRow();
        // Plain offsets keep each row out of its own transform layer.
        view.node.style.top = `${index * this.rowHeight}px`;
        view.node.dataset.index = String(index);
        view.node.setAttribute("aria-posinset", String(index + 1));
        if (view.setSize !== this.rows.length) {
          view.setSize = this.rows.length;
          view.node.setAttribute("aria-setsize", String(this.rows.length));
        }
        if (view.bound !== row || view.gen !== this.generation) view.update(row);
        view.bound = row;
        view.gen = this.generation;
        this.spacer.insertBefore(view.node, this.next);
        this.mounted.set(index, view);
      } else if (view.bound !== row || view.gen !== this.generation) {
        view.update(row);
        view.bound = row;
        view.gen = this.generation;
      }
      this.next = view.node;
    }
    this.focusIndex = -1;
    this.next = null;
  }

  private navigate(event: KeyboardEvent): void {
    const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-index]") : null;
    const current = target ? Number(target.dataset.index) : Math.floor(this.viewport.scrollTop / this.rowHeight);
    const last = this.rows.length - 1;
    if (last < 0) return;
    let index: number;
    switch (event.key) {
      case "ArrowDown": index = target ? Math.min(current + 1, last) : current; break;
      case "ArrowUp": index = Math.max(0, current - 1); break;
      case "Home": index = 0; break;
      case "End": index = last; break;
      case "PageDown": index = Math.min(last, current + Math.max(1, Math.floor(this.viewport.clientHeight / this.rowHeight))); break;
      case "PageUp": index = Math.max(0, current - Math.max(1, Math.floor(this.viewport.clientHeight / this.rowHeight))); break;
      default: return;
    }
    event.preventDefault();
    const top = index * this.rowHeight;
    if (top < this.viewport.scrollTop) this.viewport.scrollTop = top;
    if (top + this.rowHeight > this.viewport.scrollTop + this.viewport.clientHeight) {
      this.viewport.scrollTop = top + this.rowHeight - this.viewport.clientHeight;
    }
    this.render();
    const node = this.mounted.get(index)?.node;
    (node?.querySelector<HTMLInputElement>("input:not(:disabled):not([hidden])") ?? node)?.focus({ preventScroll: true });
  }
}
