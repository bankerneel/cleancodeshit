// A bounded run log. It reuses its line nodes, so a long scan never grows the DOM.
export type LineClass = "" | "p" | "ok" | "tot" | "mute" | "red";

export class Terminal {
  private readonly log: HTMLElement;
  private readonly summary: HTMLElement;
  private readonly max: number;
  private frame = 0;
  private pinned = true;

  constructor(log: HTMLElement, summary: HTMLElement, max = 200) {
    this.log = log;
    this.summary = summary;
    this.max = max;
    // Track whether the reader is at the bottom from scroll events, so a write never reads layout.
    log.addEventListener("scroll", () => {
      this.pinned = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
    }, { passive: true });
  }

  get lineCount(): number {
    return this.log.childElementCount;
  }

  write(text: string, cls: LineClass = ""): void {
    let node: HTMLElement;
    if (this.log.childElementCount >= this.max && this.log.firstElementChild instanceof HTMLElement) {
      node = this.log.firstElementChild;
    } else {
      node = document.createElement("div");
    }
    node.textContent = text;
    node.className = cls;
    this.log.append(node);
    this.follow();
  }

  clear(): void {
    this.pinned = true;
    this.log.replaceChildren();
    this.summary.replaceChildren();
    this.summary.hidden = true;
  }

  // Totals under the log. Each pair is a class and its text.
  setSummary(parts: readonly [LineClass, string][]): void {
    this.summary.replaceChildren();
    for (const [cls, text] of parts) {
      const span = document.createElement("span");
      span.className = cls;
      span.textContent = text;
      this.summary.append(span);
    }
    this.summary.hidden = parts.length === 0;
  }

  // Keep the newest line in view unless the reader scrolled up, and scroll once per frame.
  // An oversized scrollTop clamps to the bottom, so following never reads scrollHeight
  // and never forces a layout of the log in the middle of a scan batch.
  private follow(): void {
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      if (this.pinned) this.log.scrollTop = 1e9;
    });
  }
}
