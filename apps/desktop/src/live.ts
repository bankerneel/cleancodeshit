import { Channel, invoke } from "@tauri-apps/api/core";
import type { EventSink, RunEvent } from "./events.ts";
import type { ProjectFolderList } from "./projects.ts";

interface ScanBatch {
  sequence: number;
  events: RunEvent[];
}

export function liveRunId(): string {
  const id = crypto.getRandomValues(new Uint32Array(4));
  return Array.from(id, part => part.toString(16)).join("-");
}

// One read-only run in the backend: a scan, or a project search that adds to
// one. The events are the same, and so is the way to stop it.
async function stream(
  command: string, payload: (events: Channel<ScanBatch>) => Record<string, unknown>,
  runId: string, emit: EventSink, signal: AbortSignal, failure: (error: unknown) => string,
): Promise<void> {
  if (signal.aborted) {
    emit([{ type: "cancelled", run_id: runId, operation: "scan" }]);
    return;
  }
  function cancel(): void {
    void invoke("cancel_scan", { runId }).catch(() => {});
  }

  const channel = new Channel<ScanBatch>(({ sequence, events }) => {
    // Retry an early cancellation once the worker has registered the run.
    if (signal.aborted) cancel();
    if (events.length) emit(events);
    void invoke("ack_scan_batch", { runId, sequence }).catch(() => {});
  });
  signal.addEventListener("abort", cancel, { once: true });
  addEventListener("pagehide", cancel, { once: true });
  try {
    await invoke(command, payload(channel));
  } catch (error) {
    emit([{ type: "error", run_id: runId, operation: "scan", message: failure(error) }]);
  } finally {
    channel.onmessage = () => {};
    signal.removeEventListener("abort", cancel);
    removeEventListener("pagehide", cancel);
  }
}

export function scanLive(runId: string, emit: EventSink, signal: AbortSignal): Promise<void> {
  return stream("start_scan", events => ({ runId, events }), runId, emit, signal, error =>
    error === "scan_busy" ? "Another scan is still running."
      : error === "receiver_closed" ? "The scan lost its connection to this window."
      : "Could not run the local scan.");
}

// The window names a folder below the home and a number of days. Which
// folders are old, and so what a clean may remove, stays in the backend.
export function searchLive(
  search: { scanId: string; runId: string; folder: string[]; days: number },
  emit: EventSink, signal: AbortSignal,
): Promise<void> {
  const { scanId: scan_id, runId: run_id, folder, days: older_than_days } = search;
  return stream("start_project_scan", events => ({
    request: { scan_id, run_id, folder, older_than_days }, events,
  }), run_id, emit, signal, error => typeof error === "string" ? error : "");
}

export function listLive(folder: string[]): Promise<ProjectFolderList> {
  return invoke<ProjectFolderList>("list_project_folders", { folder });
}
