// The right pane for old project folders: choose a folder, wait for the
// search, then see what it found. The class owns only its own DOM. It talks
// back through callbacks, so the Desktop class stays the owner of the scan
// and the selection.
import {
  DAY_CHOICES, DEFAULT_DAYS, ageText, folderName, foundText, foundTitle, leftOutText,
  listErrorText, projectBytes,
} from "./projects.ts";
import type { ProjectFolderList, ProjectScan } from "./projects.ts";
import { formatByteSize } from "./totals.ts";

export interface ProjectPanelElements {
  title: HTMLElement;
  text: HTMLElement;
  crumbs: HTMLElement;
  list: HTMLElement;
  controls: HTMLElement;
  daysRow: HTMLElement;
  days: HTMLSelectElement;
  note: HTMLElement;
  again: HTMLButtonElement;
  back: HTMLButtonElement;
  action: HTMLButtonElement;
}

export interface ProjectPanelCallbacks {
  list: (folder: string[]) => Promise<ProjectFolderList>;
  onSearch: (folder: string[], olderThanDays: number) => void;
  onStop: () => void;
  onAdd: () => void;
  onBack: () => void;
}

type View = "choose" | "search" | "found";

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K, className = "", text = "",
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text) node.textContent = text;
  return node;
}

function button(className: string, text: string, press: () => void): HTMLButtonElement {
  const node = el("button", className, text);
  node.type = "button";
  node.addEventListener("click", press);
  return node;
}

/** The rows of a finished search. The ready step shows the same ones. */
export function projectRows(scan: ProjectScan): HTMLElement[] {
  return scan.folders.map(folder => {
    const row = el("div", "projects-found");
    const text = el("div", "projects-found__text");
    text.append(
      el("span", "projects-found__path", folder.path),
      el("span", "projects-found__age", ageText(folder.age_days)),
    );
    row.append(text, el("span", "num projects-found__size", formatByteSize(folder.bytes)));
    return row;
  });
}

export class ProjectPanel {
  private view: View = "choose";
  private folder: string[] = [];
  private listing: ProjectFolderList | null = null;
  // Answers for a folder that is no longer shown are dropped.
  private request = 0;
  private press: () => void = () => {};
  private readonly els: ProjectPanelElements;
  private readonly callbacks: ProjectPanelCallbacks;

  // Plain fields, not parameter properties, so Node can strip the types.
  constructor(els: ProjectPanelElements, callbacks: ProjectPanelCallbacks) {
    this.els = els;
    this.callbacks = callbacks;
    for (const [value, label] of DAY_CHOICES) {
      const option = el("option", "", label);
      option.value = String(value);
      els.days.append(option);
    }
    els.days.value = String(DEFAULT_DAYS);
    els.back.addEventListener("click", () => callbacks.onBack());
    els.again.addEventListener("click", () => this.choose());
    els.action.addEventListener("click", () => this.press());
  }

  get searching(): boolean {
    return this.view === "search";
  }

  /** Forget the folder. Called when a new scan starts. */
  reset(): void {
    this.request++;
    this.view = "choose";
    this.folder = [];
    this.listing = null;
    this.els.days.value = String(DEFAULT_DAYS);
  }

  open(scan: ProjectScan | null, inBin: boolean): void {
    if (scan) this.showFound(scan, inBin);
    else this.choose();
  }

  choose(note = ""): void {
    void this.browse(this.folder, note);
  }

  showSearch(): void {
    this.request++;
    const { title, text, list, action } = this.els;
    this.frame("search");
    title.textContent = `Looking in ${folderName(this.folder)}`;
    text.textContent = "Reading what is there. Nothing is changed.";
    list.replaceChildren();
    action.textContent = "Stop";
    action.disabled = false;
    this.press = () => {
      action.disabled = true;
      this.callbacks.onStop();
    };
    title.focus({ preventScroll: true });
  }

  progress(entries: number): void {
    if (this.view === "search") {
      this.els.text.textContent = `${entries.toLocaleString("en-US")} entries read. Nothing is changed.`;
    }
  }

  showFound(scan: ProjectScan, inBin: boolean): void {
    this.request++;
    const { title, text, list, note, again, action } = this.els;
    this.frame("found");
    title.textContent = foundTitle(scan);
    text.textContent = foundText(scan);
    const rows = projectRows(scan);
    if (scan.left_out.length) {
      const left = el("div", "projects-left");
      left.append(el("p", "projects-left__title", "Left alone"));
      for (const { reason, count } of scan.left_out) {
        left.append(el("p", "", leftOutText(reason, count, scan.older_than_days)));
      }
      rows.push(left);
    }
    list.replaceChildren(...rows);
    note.textContent = "";
    const bytes = projectBytes(scan);
    again.hidden = bytes === 0;
    if (bytes === 0) {
      action.textContent = "Choose another folder";
      action.disabled = false;
      this.press = () => this.choose();
    } else {
      action.textContent = inBin ? "In the flush bin" : `Add ${formatByteSize(bytes)} to the bin`;
      action.disabled = inBin;
      this.press = () => this.callbacks.onAdd();
    }
    title.focus({ preventScroll: true });
  }

  // Which parts of the pane one view has.
  private frame(view: View): void {
    this.view = view;
    const { crumbs, list, controls, daysRow, again, back } = this.els;
    crumbs.hidden = view !== "choose";
    daysRow.hidden = view !== "choose";
    controls.hidden = view === "search";
    again.hidden = view !== "found";
    back.hidden = view === "search";
    list.scrollTop = 0;
  }

  private async browse(folder: string[], note = ""): Promise<void> {
    const request = ++this.request;
    this.folder = folder;
    this.listing = null;
    this.drawChooser(note);
    this.els.title.focus({ preventScroll: true });
    try {
      const listing = await this.callbacks.list([...folder]);
      if (request !== this.request) return;
      this.listing = listing;
      this.drawChooser(note);
    } catch (error) {
      if (request !== this.request) return;
      this.drawChooser(listErrorText(error));
    }
  }

  private drawChooser(note: string): void {
    const { title, text, crumbs, list, action } = this.els;
    this.frame("choose");
    title.textContent = "Choose a project folder";
    text.textContent = "Finds folders that tools can usually make again, such as node_modules and target, in projects that have not changed for a while.";
    const steps: HTMLElement[] = ["Home", ...this.folder.slice(0, -1)].flatMap((name, index) => [
      button("projects-crumb", name, () => { void this.browse(this.folder.slice(0, index)); }),
      el("span", "projects-crumb__slash", "/"),
    ]);
    const current = el("span", "projects-crumb is-current", folderName(this.folder));
    current.setAttribute("aria-current", "location");
    crumbs.replaceChildren(...(this.folder.length ? steps : []), current);

    const listing = this.listing;
    const rows: HTMLElement[] = (listing?.folders ?? []).map(name => {
      const row = button("projects-folder", "", () => { void this.browse([...this.folder, name]); });
      const arrow = el("span", "projects-folder__open", ">");
      arrow.setAttribute("aria-hidden", "true");
      row.append(el("span", "projects-folder__name", name), arrow);
      return row;
    });
    if (listing && listing.omitted > 0) {
      rows.push(el("p", "projects-empty", `${listing.omitted.toLocaleString("en-US")} more folders are not shown.`));
    }
    if (listing && !rows.length) {
      rows.push(el("p", "projects-empty", listing.repository
        ? "This is a Git repository. It is searched as a whole."
        : "There is no other folder in here."));
    }
    list.replaceChildren(...rows);
    this.els.note.textContent = note || (this.folder.length ? "" : "Open the folder that holds your projects.");
    action.textContent = this.folder.length ? `Look in ${folderName(this.folder)}` : "Look for old folders";
    // No listing yet, or one that failed: there is nothing to search.
    action.disabled = this.folder.length === 0 || listing === null;
    this.press = () => this.callbacks.onSearch([...this.folder], Number(this.els.days.value));
  }
}
