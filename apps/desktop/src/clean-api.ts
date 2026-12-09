import { Channel, invoke } from "@tauri-apps/api/core";
import type { CleanApi } from "./clean-controller.ts";
import type {
  ManualElevatedCommands, RetryElevatedReport, RetryElevatedRequest,
} from "./clean-elevated.ts";
import type { CleanPlan, CleanReport, CleanRequest } from "./clean-flow.ts";
import type { RunEvent } from "./events.ts";

interface CleanBatch {
  sequence: number;
  events: RunEvent[];
}

export function cleanRunId(): string {
  const id = crypto.getRandomValues(new Uint32Array(4));
  return `clean-${Array.from(id, part => part.toString(16)).join("-")}`;
}

// The window sends item IDs and consent. It has no way to send a path.
export const tauriCleanApi: CleanApi = {
  plan: scanId => invoke<CleanPlan>("clean_plan", { scanId }),

  async clean(request: CleanRequest, onEvents: (events: RunEvent[]) => void): Promise<CleanReport> {
    const channel = new Channel<CleanBatch>(({ events }) => onEvents(events));
    // Close the run if the page goes away while it is working.
    const cancel = () => void invoke("cancel_clean", { runId: request.run_id }).catch(() => {});
    addEventListener("pagehide", cancel, { once: true });
    try {
      return await invoke<CleanReport>("clean", { request, events: channel });
    } finally {
      channel.onmessage = () => {};
      removeEventListener("pagehide", cancel);
    }
  },

  cancel: runId => invoke<void>("cancel_clean", { runId }),

  async retryElevated(request: RetryElevatedRequest): Promise<RetryElevatedReport> {
    const cancel = () => void invoke("cancel_elevated", { cleanRunId: request.clean_run_id }).catch(() => {});
    addEventListener("pagehide", cancel, { once: true });
    try {
      return await invoke<RetryElevatedReport>("retry_elevated", { request });
    } finally {
      removeEventListener("pagehide", cancel);
    }
  },

  cancelElevated: cleanRunId => invoke<void>("cancel_elevated", { cleanRunId }),

  manualElevatedCommands: cleanRunId =>
    invoke<ManualElevatedCommands>("manual_elevated_commands", { cleanRunId }),
};
