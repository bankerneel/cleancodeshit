const rowHeight = 52;
const overscan = 5;

interface RowView<T> {
  node: HTMLElement;
  update: (row: T) => void;
}

export class VirtualList<T> {
  private readonly spacer = document.createElement("div");
  private readonly mounted = new Map<number, RowView<T>>();
  private rows: readonly T[] = [];
  private frame = 0;

  constructor(readonly viewport: HTMLElement, private readonly createRow: (row: T, index: number) => RowView<T>) {
    this.spacer.className = "spacer";
    this.spacer.setAttribute("role", "presentation");
    viewport.append(this.spacer);
    viewport.addEventListener("scroll", () => this.invalidate(), { passive: true });
    new ResizeObserver(() => this.invalidate()).observe(viewport);
    viewport.addEventListener("keydown", event => this.navigate(event));
  }

  setRows(rows: readonly T[]): void {
    this.rows = rows;
    this.mounted.clear();
    this.spacer.replaceChildren();
    this.spacer.style.height = `${rows.length * rowHeight}px`;
    this.viewport.scrollTop = 0;
    this.invalidate();
  }

  invalidate(): void {
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      this.render();
    });
  }

  get mountedCount(): number {
    return this.mounted.size;
  }

  private render(): void {
    if (this.viewport.hidden) return;
    const visible = Math.floor(this.viewport.scrollTop / rowHeight);
    const first = Math.max(0, visible - overscan);
    const end = Math.min(this.rows.length, visible + Math.ceil(this.viewport.clientHeight / rowHeight) + overscan + 1);
    const focus = document.activeElement;
    let next: HTMLElement | null = null;
    for (const [index, view] of this.mounted) {
      if (index >= first && index < end) continue;
      if (view.node.contains(focus)) {
        if (index >= end) next = view.node;
        continue;
      }
      view.node.remove();
      this.mounted.delete(index);
    }
    // Walk backward so a newly mounted row can use the next row as its insertion point.
    for (let index = end - 1; index >= first; index--) {
      let view = this.mounted.get(index);
      if (!view) {
        view = this.createRow(this.rows[index], index);
        view.node.style.top = `${index * rowHeight}px`;
        view.node.dataset.index = String(index);
        view.node.tabIndex = -1;
        view.node.setAttribute("role", "listitem");
        view.node.setAttribute("aria-posinset", String(index + 1));
        view.node.setAttribute("aria-setsize", String(this.rows.length));
        this.spacer.insertBefore(view.node, next);
        this.mounted.set(index, view);
      }
      view.update(this.rows[index]);
      next = view.node;
    }
  }

  private navigate(event: KeyboardEvent): void {
    const target = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-index]") : null;
    const current = target ? Number(target.dataset.index) : Math.floor(this.viewport.scrollTop / rowHeight);
    const last = this.rows.length - 1;
    if (last < 0) return;
    let index: number;
    switch (event.key) {
      case "ArrowDown": index = target ? Math.min(current + 1, last) : current; break;
      case "ArrowUp": index = Math.max(0, current - 1); break;
      case "Home": index = 0; break;
      case "End": index = last; break;
      default: return;
    }
    event.preventDefault();
    const top = index * rowHeight;
    if (top < this.viewport.scrollTop) this.viewport.scrollTop = top;
    if (top + rowHeight > this.viewport.scrollTop + this.viewport.clientHeight) {
      this.viewport.scrollTop = top + rowHeight - this.viewport.clientHeight;
    }
    this.render();
    const node = this.mounted.get(index)?.node;
    (node?.querySelector<HTMLInputElement>("input:not(:disabled):not([hidden])") ?? node)?.focus({ preventScroll: true });
  }
}
