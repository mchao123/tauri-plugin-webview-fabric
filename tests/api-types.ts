import type {
  WebviewPage, NavigationResult, HistoryEntry, WebviewErrorCode,
} from "../dist/index.js";

declare const page: WebviewPage;
declare const entry: HistoryEntry;
declare const code: WebviewErrorCode;

const sent: Promise<void> = page.go(entry);
const loaded: Promise<NavigationResult> = page.go(-2, { waitUntil: "load" });
const current: Promise<HistoryEntry | null> = page.history.current();
const reloaded: Promise<NavigationResult> = page.reload({ waitUntil: "dom-ready" });
const previous: Promise<void> = page.back();
void [sent, loaded, current, reloaded, previous, code];

page.on("title", e => e.value.toUpperCase());
page.once("message", e => e.message.origin);
page.waitForEvent("loading", { filter: e => !e.value });
page.waitForFunction(n => document.links.length >= n, [2]);
page.waitForFunction(() => document.readyState === "complete");
page.go("/next", { waitUntil: "committed" });
page.screenshot({ format: "jpeg", quality: 90 });

// @ts-expect-error An index alone is not an entry.
page.go({ index: 1 });
// @ts-expect-error Snapshots are read-only.
entry.index = 1;
// @ts-expect-error PNG has no quality setting.
page.screenshot({ format: "png", quality: 75 });
// @ts-expect-error Navigation stages are checked.
page.forward({ waitUntil: "loaded" });
