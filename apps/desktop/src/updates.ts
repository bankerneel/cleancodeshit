// What the window shows about newer versions. The backend asks GitHub, loads
// and checks the file. This side only gets a version number and how far it is,
// and never an address.
export type UpdateOutcome = "newer" | "current" | "failed" | "skipped";
export type UpdateCheck = { outcome: UpdateOutcome; version: string | null; installable: boolean };
export type UpdateState = { current: string; daily: boolean; first: boolean };

export type UpdateApi = {
  state(): Promise<unknown>;
  check(byHand: boolean): Promise<unknown>;
  setDaily(daily: boolean): Promise<unknown>;
  openPage(): Promise<unknown>;
  install(progress: (value: unknown) => void): Promise<unknown>;
  cancelInstall(): Promise<unknown>;
};

// The bar under the header. "first" says once that the app looks for updates.
export type UpdateNotice = "first" | "newer" | null;
export type UpdateView = {
  known: boolean;
  daily: boolean;
  checking: boolean;
  newer: string | null;
  notice: UpdateNotice;
  noticeText: string;
  // The line under the button in the More menu.
  line: string;
  // Whether the app can install the newer version. Otherwise it has its page.
  installable: boolean;
  install: InstallView | null;
};

// The dialog over the whole window, so nothing else starts meanwhile.
export type InstallView = {
  stage: "download" | "install" | "failed";
  title: string;
  text: string;
  percent: number | null;
  // Whether to offer the release page. Not for a file with a wrong signature.
  page: boolean;
};

const versionShape = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

function isVersion(value: unknown): value is string {
  return typeof value === "string" && value.length <= 64 && versionShape.test(value);
}

export function readUpdateState(value: unknown): UpdateState | null {
  const state = value as UpdateState | null | undefined;
  if (!isVersion(state?.current) || typeof state.daily !== "boolean") return null;
  return { current: state.current, daily: state.daily, first: state.first === true };
}

export function readUpdateCheck(value: unknown): UpdateCheck {
  const check = value as UpdateCheck | null | undefined;
  if (check?.outcome === "newer" && isVersion(check.version)) {
    return { outcome: "newer", version: check.version, installable: check.installable === true };
  }
  const outcome = check?.outcome === "current" || check?.outcome === "skipped" ? check.outcome : "failed";
  return { outcome, version: null, installable: false };
}

// What went wrong, by the word from the backend.
const installErrors: Record<string, string> = {
  busy: "A scan or a flush is still running. Try again when it has ended.",
  nothing_newer: "There is nothing newer to install.",
  download_failed: "The download did not finish. Check your connection and try again.",
  refused: "The file does not carry the right signature for this version, so it was not installed. Do not install it by hand either. Please report this on GitHub.",
  cannot_replace: "This copy of the app cannot be replaced from here. Download the new version from its release page instead.",
};
const installFailed = "The new version could not be put in place. You can download it from its release page instead.";

function installError(error: unknown): string {
  if (typeof error === "string") return (Object.hasOwn(installErrors, error) && installErrors[error]) || installFailed;
  const kept = (error as { old_app_moved?: unknown } | null)?.old_app_moved;
  return typeof kept === "string" ? `${installFailed} Your old app is now at ${kept}.` : installFailed;
}

const firstText = "This app now asks GitHub once a day if there is a newer version. It sends nothing about you and installs nothing by itself.";

const stillRunning = "Another check is still running. Try again in a moment.";
const notSaved = "Could not save this choice. It holds until you close the app.";

export class Updates {
  private current = "";
  private view: UpdateView = {
    known: false, daily: false, checking: false, newer: null, notice: null, noticeText: "", line: "",
    installable: false, install: null,
  };
  private saving: Promise<void> = Promise.resolve();
  // A check by hand got a real answer, which is later than the one at the start.
  private answered = false;
  private installing = false;
  // A message whose bar waits for a better moment.
  private waiting: { notice: UpdateNotice; text: string } | null = null;
  private readonly api: UpdateApi;
  private readonly render: (view: UpdateView) => void;
  private readonly announce: (text: string) => void;
  private readonly calm: () => boolean;

  // `calm` says whether a bar may appear without moving something that the
  // person is about to press.
  constructor(
    api: UpdateApi, render: (view: UpdateView) => void, announce: (text: string) => void, calm: () => boolean,
  ) {
    this.api = api;
    this.render = render;
    this.announce = announce;
    this.calm = calm;
  }

  private show(change: Partial<UpdateView>): void {
    this.view = { ...this.view, ...change };
    this.render(this.view);
  }

  private newerText(version: string): string {
    return `Version ${version} is out. You have ${this.current}.`;
  }

  async start(): Promise<void> {
    const state = readUpdateState(await this.api.state().catch(() => null));
    if (!state) return;
    this.current = state.current;
    this.show({ known: true, daily: state.daily });
    if (!state.daily) return;
    if (state.first) {
      this.tell("first", firstText);
      return;
    }
    const check = readUpdateCheck(await this.api.check(false).catch(() => null));
    // Quiet unless there is something new.
    if (!check.version || this.answered) {
      if (this.view.line === stillRunning) this.show({ line: "" });
      return;
    }
    this.show({ newer: check.version, installable: check.installable });
    this.tell("newer", this.newerText(check.version));
  }

  // In the bar, or first in the menu when a bar would be in the way.
  private tell(notice: UpdateNotice, text: string): void {
    this.waiting = { notice, text };
    this.show({ line: text });
    this.announce(text);
    this.resume();
  }

  // For the window to call when the screen has changed.
  resume(): void {
    if (!this.waiting || !this.calm()) return;
    const { notice, text } = this.waiting;
    this.waiting = null;
    this.show({ notice, noticeText: text, line: notice === "first" && this.view.line === text ? "" : this.view.line });
  }

  async checkNow(): Promise<void> {
    if (!this.view.known || this.view.checking) return;
    const looking = "Looking for a newer version...";
    this.show({ checking: true, line: looking });
    this.announce(looking);
    const check = readUpdateCheck(await this.api.check(true).catch(() => null));
    const line = check.version ? this.newerText(check.version)
      : check.outcome === "current" ? `You have the newest version, ${this.current}.`
      : check.outcome === "skipped" ? stillRunning
      : "Could not check for a newer version. Try again later.";
    if (check.outcome !== "skipped") this.answered = true;
    // A failed check does not take back what an earlier one found.
    const newer = check.outcome === "newer" || check.outcome === "current" ? check.version : this.view.newer;
    // What the bar said may no longer hold. The menu has the answer.
    const notice = this.view.notice === "newer" ? null : this.view.notice;
    if (this.waiting?.notice === "newer") this.waiting = null;
    const installable = check.outcome === "newer" ? check.installable : newer !== null && this.view.installable;
    this.show({ checking: false, line, newer, notice, installable });
    this.announce(line);
  }

  setDaily(daily: boolean): Promise<void> {
    this.show({ daily, notice: this.view.notice === "first" ? null : this.view.notice });
    if (this.waiting?.notice === "first") this.waiting = null;
    if (this.view.line === firstText) this.show({ line: "" });
    // One after the other, so the last choice is the one that stays.
    this.saving = this.saving.then(() => this.api.setDaily(daily)).then(() => {
      if (this.view.line === notSaved) this.show({ line: "" });
      this.announce(daily ? "The daily check is on." : "The daily check is off. Check for updates is in the More menu.");
    }, () => {
      this.show({ line: notSaved });
      this.announce(notSaved);
    });
    return this.saving;
  }

  async openPage(): Promise<void> {
    try {
      await this.api.openPage();
      this.show({ notice: null });
    } catch {
      const line = "Could not open your browser. The new version is on the project's GitHub releases page.";
      const install = this.view.install && { ...this.view.install, text: line };
      this.show({ line, noticeText: line, install });
      this.announce(line);
    }
  }

  // Loads, checks and installs the newer version. The app then restarts, so
  // this only comes back when something went wrong or somebody stopped it.
  async install(): Promise<void> {
    const version = this.view.newer;
    if (!version || !this.view.installable || this.installing) return;
    this.installing = true;
    const title = `Updating to version ${version}`;
    const download = (percent: number): InstallView => ({
      stage: "download", title, percent, page: false, text: "Loading it from GitHub. Nothing has changed yet.",
    });
    this.show({ install: download(0) });
    this.announce(`${title}. Loading it from GitHub.`);
    try {
      await this.api.install(value => {
        const progress = value as { stage?: unknown; percent?: unknown } | null;
        if (!this.installing) return;
        if (progress?.stage === "download" && typeof progress.percent === "number") {
          this.show({ install: download(Math.min(100, Math.max(0, progress.percent))) });
        } else if (progress?.stage === "install") {
          const text = "The signature is being checked and the new version put in place. The app then closes and opens again. If it stays closed, open it yourself.";
          this.show({ install: { stage: "install", title, percent: null, page: false, text } });
          this.announce(text);
        }
      });
      this.installing = false;
    } catch (error) {
      this.installing = false;
      if (error === "cancelled") {
        this.show({ install: null });
        this.announce("The update was stopped. Nothing has changed.");
        return;
      }
      const text = installError(error);
      this.show({ install: { stage: "failed", title: "The app was not updated", percent: null, page: error !== "refused" && error !== "busy", text } });
      this.announce(text);
    }
  }

  // Stops a download, or closes the message that it failed.
  leaveInstall(): void {
    const stage = this.view.install?.stage;
    if (stage === "failed") this.show({ install: null });
    else if (stage === "download") void this.api.cancelInstall().catch(() => undefined);
  }

  dismiss(): void {
    this.show({ notice: null });
  }
}
