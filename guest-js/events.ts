import type { EventName, FabricEvent, PageMessage, PageInfo, Release } from "./index.js";

type Details<K> =
  K extends "url" | "title" ? { value: string } :
  K extends "loading" ? { value: boolean } :
  K extends "message" ? { message: PageMessage; name: string } :
  K extends "nativeCreated" | "nativeDestroyed" ? { nativeGeneration: number; reason: string } :
  K extends "navigationStarted" | "navigationCommitted" | "domReady" |
    "loadFinished" | "loadFailed" | "locationChanged" ? { navigationId: string; url: string } :
  unknown;

export type EventOf<K extends EventName> = K extends EventName
  ? FabricEvent & { type: K } & Details<K> : never;
export type EventHandler<K extends EventName> = (event: EventOf<K>) => unknown;

export type Handler = (event: FabricEvent) => unknown;

export interface Listener {
  type: EventName;
  handler: Handler;
  generation?: number;
  once?: Release;
  fired?: boolean;
  waiter?: boolean;
}
export const listeners = new Set<Listener>();

export function eventWait<K extends EventName>(
  type: K, generation: number, filter?: (event: EventOf<K>) => boolean,
) {
  let listener!: Listener;
  const reply = new Promise<EventOf<K>>((resolve, reject) => {
    listener = {
      type, generation, waiter: true,
      handler(event) {
        const value = event as EventOf<K>;
        try {
          if (filter && !filter(value)) return;
          resolve(value);
        } catch (error) {
          reject(error);
        }
        listeners.delete(listener);
      },
    };
    listeners.add(listener);
  });
  return { listener, reply };
}

export function report(page: PageInfo, error: unknown) {
  void notify({ type: "error", pageId: page.id, page, error }).catch(
    console.error,
  );
}
export async function notify(event: FabricEvent) {
  let result: boolean | string = true;
  const matching = [...listeners].filter((l) =>
    l.type === event.type && (l.generation === undefined || l.generation === event.page.generation)
  );
  // Deliver waits in arrival order even when an earlier handler awaits work.
  for (const l of matching) if (l.waiter) l.handler(event);
  for (const l of matching) {
    if (l.waiter || l.fired || !listeners.has(l)) continue;
    if (l.once) l.fired = true;
    try {
      const reply = await l.handler(event);
      if (!listeners.has(l)) continue;
      if (event.type.startsWith("before")) {
        if (reply === false) return false;
        if (typeof reply === "string") result = reply;
      }
    } catch (error) {
      if (!listeners.has(l)) continue;
      if (event.type === "error") console.error(error);
      else report(event.page, error);
      if (event.type.startsWith("before")) return false;
    } finally {
      if (l.once) await l.once();
    }
  }
  return result;
}
