import { invoke } from "@tauri-apps/api/core";
import type { ElevatedApi, ElevatedPlan, ElevatedReport } from "./elevated-flow.ts";

// The window sends item IDs and the id of the confirmed list. It has no way to
// send a path, and the password goes to macOS, never through here.
export const tauriElevatedApi: ElevatedApi = {
  plan: (scanId, itemIds) => invoke<ElevatedPlan>("elevated_plan", { scanId, itemIds }),
  remove: request => invoke<ElevatedReport>("remove_elevated", { request }),
  cancel: runId => invoke<void>("cancel_clean", { runId }),
};
