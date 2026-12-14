import { Channel } from "@tauri-apps/api/core";
import { call, WebviewError } from "./bridge.js";
import { Surface, layoutFor, type Presentation } from "./surface.js";
export { WebviewError };
export type { Presentation };

export type PageState =
  | "logical"
  | "mounted"
  | "moving"
  | "suspended"
  | "closing"
  | "closed"
  | "crashed";
export type DisplayMode = "auto" | "preview";
export type UserProfile =
  | "ephemeral"
  | "main"
  | { custom: string };

export interface PageOptions {
  id: string;
  url: string;
  /** Defaults to an isolated session per native WebView. */
  profile?: UserProfile;
  keepAlive?: boolean | number;
}
export interface PageInfo extends Required<PageOptions> {
  generation: number;
  revision: number;
  state: PageState;
  active: string | null;
  currentUrl: string;
  title: string;
  loading: boolean;
}
export type EventName =
  | "beforeMount"
  | "beforeMove"
  | "beforeClose"
  | "beforeWindowClose"
  | "created"
  | "mounted"
  | "moved"
  | "unmounted"
  | "closed"
  | "windowClosing"
  | "stateChanged"
  | "presentationChanged"
  | "title"
  | "url"
  | "loading"
  | "crashed"
  | "error";
export interface FabricEvent {
  type: EventName;
  pageId: string;
  page: Readonly<PageInfo>;
  from?: string;
  replaced?: string;
  detail?: { targets?: string[]; to?: string; returning?: boolean };
  presentation?: Presentation;
  error?: unknown;
  value?: string | boolean;
}
type Handler = (event: FabricEvent) => unknown;

const listeners = new Set<{
  type: EventName;
  handler: Handler;
  generation?: number;
}>();
const handles = new Map<number, WebviewPage>();
const slots = new Map<string, WebviewMount>();
const occupied = new WeakMap<HTMLElement, WebviewMount>();
const snapshots = new WeakMap<WebviewPage, PageInfo>();
let connection: Promise<void> | undefined;
let observer: MutationObserver | undefined;

function connect() {
  return (connection ??= call("subscribe", {
    channel: new Channel<FabricEvent & { request?: number }>((event) => {
      void receive(event).catch(console.error);
    }),
  }).catch((error) => {
    connection = undefined;
    throw error;
  }));
}
function hooks() {
  return call("set_hooks", {
    hooks: [
      ...new Set(
        [...listeners].map((l) => l.type).filter((t) => t.startsWith("before")),
      ),
    ],
  });
}
async function listen(type: EventName, handler: Handler, generation?: number) {
  await connect();
  const record = { type, handler, generation };
  listeners.add(record);
  try {
    if (type.startsWith("before")) await hooks();
  } catch (e) {
    listeners.delete(record);
    throw e;
  }
  return async () => {
    if (listeners.delete(record) && type.startsWith("before")) await hooks();
  };
}
function report(page: PageInfo, error: unknown) {
  void notify({ type: "error", pageId: page.id, page, error }).catch(
    console.error,
  );
}
async function notify(event: FabricEvent) {
  let result: boolean | string = true;
  for (const l of [...listeners]) {
    if (
      l.type !== event.type ||
      (l.generation !== undefined && l.generation !== event.page.generation)
    )
      continue;
    try {
      const reply = await l.handler(event);
      if (event.type.startsWith("before")) {
        if (reply === false) return false;
        if (typeof reply === "string") result = reply;
      }
    } catch (error) {
      if (event.type === "error") console.error(error);
      else report(event.page, error);
      if (event.type.startsWith("before")) return false;
    }
  }
  return result;
}
function apply(info: PageInfo) {
  const page = handles.get(info.generation);
  if (page && page.info.revision > info.revision) return;
  if (page) snapshots.set(page, Object.freeze({ ...info }));
  for (const mount of slots.values()) {
    if (mount.page.info.generation !== info.generation) continue;
    if (info.state === "closed") mount.release();
    else if (info.active === mount.token) mount.activate();
    else mount.pause();
  }
  if (info.state === "closed") handles.delete(info.generation);
}
async function receive(event: FabricEvent & { request?: number }) {
  if (event.request !== undefined && String(event.type) === "measure") {
    const mount = slots.get(event.detail?.to ?? "");
    await call("resolve_hook", {
      request: event.request,
      result: mount?.element.isConnected
        ? layoutFor(mount.element, "preview")
        : false,
    });
    return;
  }
  if (event.request !== undefined) {
    const result = await notify(event);
    await call("resolve_hook", { request: event.request, result });
    return;
  }
  const previous = handles.get(event.page.generation)?.state;
  if (event.replaced) slots.get(event.replaced)?.release();
  apply(event.page);
  await notify(event);
  if (
    previous &&
    previous !== event.page.state &&
    event.type !== "stateChanged"
  )
    await notify({ ...event, type: "stateChanged" });
  if (event.type === "closed") {
    for (const l of listeners)
      if (l.generation === event.page.generation) listeners.delete(l);
    await hooks();
  }
}
function handle(info: PageInfo) {
  let page = handles.get(info.generation);
  if (!page) {
    page = new WebviewPage(info);
    handles.set(info.generation, page);
  }
  apply(info);
  return page;
}

export const WebviewFabric = {
  async create(options: PageOptions) {
    return create(options, false);
  },
  async getOrCreate(options: PageOptions) {
    return create(options, true);
  },
  async get(id: string) {
    await connect();
    return handle(await call<PageInfo>("get_page", { id }));
  },
  async has(id: string) {
    try {
      await call("get_page", { id });
      return true;
    } catch (e) {
      if (e instanceof WebviewError && e.code === "PAGE_NOT_FOUND")
        return false;
      throw e;
    }
  },
  async list() {
    await connect();
    return (await call<PageInfo[]>("list_pages")).map(handle);
  },
  /** Clear browsing data for all pages sharing a custom profile, including open pages. */
  async clearCustomProfile(name: string) {
    return call("clear_custom_profile", { name });
  },
  async close(id: string) {
    return (await WebviewFabric.get(id)).close();
  },
  on(type: EventName, handler: Handler) {
    return listen(type, handler);
  },
};
async function create(options: PageOptions, reuse: boolean) {
  await connect();
  return handle(await call<PageInfo>("create_page", { options, reuse }));
}

export class WebviewPage {
  private closing?: Promise<void>;
  /** @internal */
  constructor(info: PageInfo) {
    snapshots.set(this, Object.freeze({ ...info }));
  }
  get info(): Readonly<PageInfo> {
    return snapshots.get(this)!;
  }
  get id() {
    return this.info.id;
  }
  get state() {
    return this.info.state;
  }
  get title() {
    return this.info.title;
  }
  get url() {
    return this.info.currentUrl;
  }
  get loading() {
    return this.info.loading;
  }
  on(type: EventName, handler: Handler) {
    return listen(type, handler, this.info.generation);
  }
  mount(element: HTMLElement, options: { displayMode?: DisplayMode } = {}) {
    return attach(this, element, options.displayMode ?? "auto");
  }
  private action(action: string | { navigate: string }) {
    return call("navigate_page", {
      id: this.id,
      generation: this.info.generation,
      action,
    });
  }
  navigate(url: string) {
    return this.action({ navigate: url });
  }
  back() {
    return this.action("back");
  }
  forward() {
    return this.action("forward");
  }
  reload() {
    return this.action("reload");
  }
  stop() {
    return this.action("stop");
  }
  close() {
    if (this.state === "closed") return Promise.resolve();
    return (this.closing ??= call("close_page", {
      id: this.id,
      generation: this.info.generation,
    })
      .then(() => {
        apply({
          ...this.info,
          state: "closed",
          active: null,
          revision: this.info.revision + 1,
        });
      })
      .catch((e) => {
        this.closing = undefined;
        throw e;
      }));
  }
}

function monitor() {
  if (observer) return;
  observer = new MutationObserver(() => {
    for (const mount of slots.values())
      if (!mount.element.isConnected)
        requestAnimationFrame(() => {
          if (!mount.element.isConnected)
            void mount.unmount().catch((e) => report(mount.page.info, e));
        });
  });
  observer.observe(document, { childList: true, subtree: true });
}
async function attach(
  page: WebviewPage,
  element: HTMLElement,
  mode: DisplayMode,
  replace?: string,
) {
  if (!element?.isConnected || element.ownerDocument !== document)
    throw new WebviewError("CONTAINER_INVALID");
  if (occupied.has(element)) throw new WebviewError("CONTAINER_OCCUPIED");
  if (page.state === "closed") throw new WebviewError("PAGE_CLOSED");
  const mount = new WebviewMount(page, element, mode);
  occupied.set(element, mount);
  slots.set(mount.token, mount);
  monitor();
  try {
    const info = await call<PageInfo>("mount_page", {
      id: page.id,
      generation: page.info.generation,
      token: mount.token,
      layout: layoutFor(element, "preview"),
      replace,
    });
    if (replace) slots.get(replace)?.release();
    apply(info);
    if (!element.isConnected) {
      await mount.unmount();
      throw new WebviewError("CONTAINER_INVALID");
    }
    return mount;
  } catch (e) {
    mount.release();
    throw e;
  }
}

export class WebviewMount {
  readonly token = crypto.randomUUID();
  private surface?: Surface;
  private releasing?: Promise<void>;
  /** @internal */
  constructor(
    readonly page: WebviewPage,
    readonly element: HTMLElement,
    private mode: DisplayMode,
  ) {}
  get active() {
    return !!this.surface;
  }
  get presentation(): Presentation {
    return this.surface?.presentation ?? "hidden";
  }
  get displayMode() {
    return this.mode;
  }
  /** @internal */
  activate() {
    if (this.surface || this.releasing) return;
    if (!this.element.isConnected) {
      void this.unmount().catch((e) => report(this.page.info, e));
      return;
    }
    this.surface = new Surface(this.page.id, this.token, (e) => {
      if (this.active) report(this.page.info, e);
    });
    this.surface.start(this.element, this.mode === "preview");
  }
  /** @internal */
  pause() {
    this.surface?.dispose();
    this.surface = undefined;
  }
  /** @internal */
  release() {
    this.pause();
    slots.delete(this.token);
    if (occupied.get(this.element) === this) occupied.delete(this.element);
    if (!slots.size) {
      observer?.disconnect();
      observer = undefined;
    }
  }
  async moveTo(element: HTMLElement) {
    if (!this.active) throw new WebviewError("INACTIVE_MOUNT");
    if (element === this.element) return this;
    return attach(this.page, element, this.mode, this.token);
  }
  async setDisplayMode(mode: DisplayMode) {
    if (!this.surface) throw new WebviewError("INACTIVE_MOUNT");
    await this.surface.force(mode === "preview");
    this.mode = mode;
  }
  unmount() {
    if (!slots.has(this.token)) return Promise.resolve();

    return (this.releasing ??= call("unmount_page", {
      id: this.page.id,
      generation: this.page.info.generation,
      token: this.token,
    })
      .then(() => this.release())
      .catch((e) => {
        this.releasing = undefined;
        throw e;
      }));
  }
}
