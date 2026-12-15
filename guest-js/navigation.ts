import type { HistoryEntry } from "./history.js";
import type { LoadState, WaitOptions } from "./index.js";
import { WebviewError } from "./bridge.js";

export type NavigationOptions = WaitOptions & { waitUntil: LoadState };
export type NavigationTarget = string | number | HistoryEntry;

export function actionFor(target: NavigationTarget, pageId: string, generation: number) {
  if (typeof target === "string") return { navigate: target };
  if (typeof target === "number") {
    if (!Number.isInteger(target) || target < -2147483648 || target > 2147483647)
      throw new WebviewError("INVALID_OPTIONS");
    return { offset: target };
  }
  if (!target || target.pageId !== pageId || target.generation !== generation ||
      !Number.isSafeInteger(target.id) || !Number.isSafeInteger(target.nativeGeneration))
    throw new WebviewError("STALE_HISTORY_ENTRY");
  return { entry: { id: target.id, nativeGeneration: target.nativeGeneration } };
}
