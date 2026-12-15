import type { PageInfo } from "./index.js";
import { call } from "./bridge.js";

export interface HistoryEntry {
  readonly id: number;
  readonly index: number;
  readonly url: string;
  readonly title: string;
  readonly userTypedUrl: string;
  readonly transitionType: string;
  readonly pageId: string;
  readonly generation: number;
  readonly nativeGeneration: number;
}

export interface HistorySnapshot {
  readonly currentIndex: number;
  readonly entries: readonly HistoryEntry[];
}

export interface WebviewHistory {
  list(): Promise<HistorySnapshot>;
  current(): Promise<HistoryEntry | null>;
  clear(): Promise<void>;
}

export function historyFor(
  identity: () => { id: string; generation: number },
  apply: (page: PageInfo) => void,
): WebviewHistory {
  async function list(): Promise<HistorySnapshot> {
    const { id, generation } = identity();
    const snapshot = await call<{
      currentIndex: number;
      nativeGeneration: number;
      entries: Omit<HistoryEntry, "index" | "pageId" | "generation" | "nativeGeneration">[];
    }>("get_history", { id, generation });
    return {
      currentIndex: snapshot.currentIndex,
      entries: snapshot.entries.map((entry, index) => ({
        ...entry, index, pageId: id, generation,
        nativeGeneration: snapshot.nativeGeneration,
      })),
    };
  }
  return {
    list,
    async current() {
      const { entries, currentIndex } = await list();
      return entries[currentIndex] ?? null;
    },
    async clear() {
      apply(await call<PageInfo>("clear_history", identity()));
    },
  };
}
