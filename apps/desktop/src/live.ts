import { Channel, invoke } from "@tauri-apps/api/core";
import type { EventSink, RunEvent } from "./events.ts";

interface ScanBatch {
  sequence: number;
  events: RunEvent[];
}

export function liveRunId(): string {
  const id = crypto.getRandomValues(new Uint32Array(4));
  return Array.from(id, part => part.toString(16)).join("-");
}

export async function scanLive(runId: string, emit: EventSink, signal: AbortSignal): Promise<void> {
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
    await invoke("start_scan", { runId, events: channel });
  } catch (error) {
    const message = error === "scan_busy" ? "Another scan is still running."
      : error === "receiver_closed" ? "The scan lost its connection to this window."
      : "Could not run the local scan.";
    emit([{ type: "error", run_id: runId, operation: "scan", message }]);
  } finally {
    channel.onmessage = () => {};
    signal.removeEventListener("abort", cancel);
    removeEventListener("pagehide", cancel);
  }
}
