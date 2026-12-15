import { waitSource, selectorMatches, type SelectorState } from "./automation.js";
import {
  eventWait, listeners, notify, report,
  type EventOf, type EventHandler, type Handler, type Listener,
} from "./events.js";
export type { EventOf, EventHandler } from "./events.js";
export type { SelectorState } from "./automation.js";
import { historyFor } from "./history.js";
import { actionFor, type NavigationTarget, type NavigationOptions } from "./navigation.js";
export type { HistoryEntry, HistorySnapshot, WebviewHistory } from "./history.js";
export type { NavigationOptions, NavigationTarget } from "./navigation.js";
import { Channel } from "@tauri-apps/api/core";
import { call, WebviewError } from "./bridge.js";
import { Surface, previewLayout, textureAvailable, type Presentation, type PreviewBackend } from "./surface.js";
export { WebviewError };
export type { WebviewErrorCode } from "./bridge.js";
export type { Presentation, PreviewBackend };

export type PageState =
  | "logical"
  | "mounted"
  | "moving"
  | "suspended"
  | "closing"
  | "closed"
  | "crashed";
export type DisplayMode = "auto" | "preview";
export interface MountOptions {
  displayMode?: DisplayMode;
  previewBackend?: PreviewBackend;
}
export type UserProfile = "ephemeral" | "main" | { custom: string };

export type Release = () => Promise<void>;
export type LoadState = "committed" | "dom-ready" | "load";
export type ScriptTiming = "document-start" | "document-ready" | "document-end";
export interface FramePolicy {
  allowedOrigins: readonly string[];
  mainFrameOnly?: boolean;
}
export interface InitScript extends FramePolicy {
  source: string;
  runAt?: ScriptTiming;
}
export interface WaitOptions {
  timeout?: number;
  signal?: AbortSignal;
}
export interface DocumentOptions extends WaitOptions {
  documentId?: string;
}
export type CookieKey = {
  name: string;
  domain?: string | null;
  path?: string;
};
export type PageCookie = CookieKey & {
  value: string;
  /** Unix milliseconds. Omit or pass null for a session cookie. */
  expires?: number | null;
  secure?: boolean;
  sameSite?: "strict" | "lax" | "none";
};
export type BrowsingDataType = "cookies" | "cache" | "localStorage" | "indexedDB";
export type ScreenshotOptions =
  | { format?: "png"; quality?: never }
  | { format: "jpeg"; quality?: number };
export interface NavigationResult {
  navigationId: string;
  documentId: string;
  url: string;
}
export type JsonValue =
  null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };
export interface PageMessage {
  payload: JsonValue;
  origin: string;
  documentId: string;
  frameId: string;
  isMainFrame: boolean;
}

export interface PageOptions {
  preload?: boolean;
  /** Defaults to "release-native", keeping the logical page and listeners. */
  idleAction?: "close" | "release-native";
  initializationScripts?: readonly InitScript[];
  messaging?: FramePolicy;
  id: string;
  url: string;
  /** Defaults to an isolated session per native WebView. */
  profile?: UserProfile;
  /** Idle delay in milliseconds (default 5000). True keeps the native view alive. */
  keepAlive?: boolean | number;
}
export interface PageInfo extends Required<
  Omit<PageOptions, "initializationScripts" | "messaging">
> {
  preloading: boolean;
  nativeCreated: boolean;
  nativeGeneration: number | null;
  navigationId: string | null;
  documentId: string | null;
  loadState: LoadState | null;
  loadError: string | null;
  canGoBack: boolean;
  canGoForward: boolean;
  messagingEnabled: boolean;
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
  | "nativeCreated"
  | "nativeDestroyed"
  | "message"
  | "historyChanged"
  | "navigationStarted"
  | "navigationCommitted"
  | "domReady"
  | "loadFinished"
  | "loadFailed"
  | "locationChanged"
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
  name?: string;
  message?: PageMessage;
  reason?: string;
  nativeGeneration?: number;
  navigationId?: string;
  documentId?: string;
  url?: string;
  isMainFrame?: boolean;
  isSameDocument?: boolean;
  from?: string;
  replaced?: string;
  detail?: { targets?: string[]; to?: string; returning?: boolean };
  presentation?: Presentation;
  error?: unknown;
  value?: string | boolean;
}
const watchers = new Set<() => void>();
const stages: LoadState[] = ["committed", "dom-ready", "load"];
function validate(value: unknown, seen = new Set<unknown>()) {
  if (
    value === null ||
    typeof value === "string" ||
    typeof value === "boolean" ||
    Number.isFinite(value)
  )
    return;
  if (typeof value !== "object" || seen.has(value))
    throw new WebviewError(
      "SERIALIZATION_FAILED",
      undefined,
      "before-dispatch",
    );
  seen.add(value);
  if (Array.isArray(value)) {
    for (const item of value) validate(item, seen);
  } else {
    const prototype = Object.getPrototypeOf(value);
    if (prototype !== Object.prototype && prototype !== null)
      throw new WebviewError(
        "SERIALIZATION_FAILED",
        undefined,
        "before-dispatch",
      );
    for (const item of Object.values(value)) validate(item, seen);
  }
  seen.delete(value);
}
type Shared = { info: Readonly<PageInfo>; closing?: Promise<void> };
const pages = new Map<number, Shared>();
const clientId = crypto.randomUUID();
const slots = new Map<string, WebviewMount>();
const occupied = new WeakMap<HTMLElement, WebviewMount>();

let connection: Promise<void> | undefined;
let observer: MutationObserver | undefined;

interface CursorUpdate {
  type: "cursor";
  token: string;
  cursor: string;
}
function connect() {
  return (connection ??= call("subscribe", {
    clientId,
    channel: new Channel<CursorUpdate | (FabricEvent & { request?: number })>(
      (event) => {
        if (event.type === "cursor") {
          slots.get(event.token)?.setCursor(event.cursor);
          return;
        }
        void receive(event).catch(console.error);
      },
    ),
  }).catch((error) => {
    connection = undefined;
    throw error;
  }));
}
function hooks() {
  return call("set_hooks", {
    clientId,
    hooks: [
      ...new Set(
        [...listeners].map((l) => l.type).filter((t) => t.startsWith("before")),
      ),
    ],
  });
}
async function listen(type: EventName, handler: Handler, generation?: number, once?: Release) {
  await connect();
  const record: Listener = { type, handler, generation, once };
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
function apply(info: PageInfo) {
  const page = pages.get(info.generation);
  if (page && page.info.revision > info.revision) return;
  const snapshot = Object.freeze({ ...info });
  if (page) page.info = snapshot;
  else if (info.state !== "closed")
    pages.set(info.generation, { info: snapshot });
  for (const mount of slots.values()) {
    if (mount.page.info.generation !== info.generation) continue;
    if (info.state === "closed" || info.state === "crashed") mount.release();
    else if (info.active === mount.token) mount.activate();
    else mount.pause();
  }
  for (const update of watchers) update();
  if (info.state === "closed") pages.delete(info.generation);
}
async function receive(event: FabricEvent & { request?: number }) {
  if (event.request !== undefined && String(event.type) === "measure") {
    const mount = slots.get(event.detail?.to ?? "");
    await call("resolve_hook", {
      request: event.request,
      result: mount?.element.isConnected
        ? previewLayout(mount.element, mount.previewBackend)
        : false,
    });
    return;
  }
  if (event.request !== undefined) {
    const result = await notify(event);
    await call("resolve_hook", { request: event.request, result });
    return;
  }
  const current = pages.get(event.page.generation)?.info;
  const previous = current?.state;
  if (
    current &&
    current.revision > event.page.revision &&
    event.type === "message" &&
    current.documentId !== event.message?.documentId
  )
    return;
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
  const shared = pages.get(info.generation) ?? { info };
  pages.set(info.generation, shared);
  apply(info);
  return new WebviewPage(shared);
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
  listInfo() {
    return call<PageInfo[]>("list_pages");
  },
  async list() {
    await connect();
    return (await WebviewFabric.listInfo()).map(handle);
  },
  /** Clear browsing data for all pages sharing a custom profile, including open pages. */
  async clearCustomProfile(name: string) {
    return call("clear_custom_profile", { name });
  },
  async close(id: string, options?: { generation: number }) {
    if (options) return call("close_page", { id, ...options });
    return (await WebviewFabric.get(id)).close();
  },
  on<K extends EventName>(type: K, handler: EventHandler<K>) {
    return listen(type, handler as Handler);
  },
  once<K extends EventName>(type: K, handler: EventHandler<K>) {
    const off: Promise<Release> = listen(
      type, handler as Handler, undefined, async () => (await off)(),
    );
    return off;
  },
};
function validatePolicy(policy: FramePolicy) {
  if (
    !Array.isArray(policy?.allowedOrigins) ||
    !policy.allowedOrigins.length ||
    policy.allowedOrigins.some((o) => typeof o !== "string") ||
    (policy.mainFrameOnly !== undefined &&
      typeof policy.mainFrameOnly !== "boolean")
  )
    throw new WebviewError("INVALID_OPTIONS");
  if (
    ("source" in policy && typeof policy.source !== "string") ||
    ("runAt" in policy &&
      policy.runAt !== undefined &&
      !["document-start", "document-ready", "document-end"].includes(
        String(policy.runAt),
      ))
  )
    throw new WebviewError("INVALID_OPTIONS");
}
async function create(options: PageOptions, reuse: boolean) {
  await connect();
  for (const policy of [
    ...(options.initializationScripts ?? []),
    ...(options.messaging ? [options.messaging] : []),
  ])
    validatePolicy(policy);
  const ms = options.keepAlive;
  if (
    (options.idleAction !== undefined &&
      !["close", "release-native"].includes(options.idleAction)) ||
    (options.preload !== undefined && typeof options.preload !== "boolean")
  )
    throw new WebviewError("INVALID_OPTIONS");
  if (
    (typeof ms === "number" && (!Number.isSafeInteger(ms) || ms < 0)) ||
    (options.preload && (ms === false || ms === 0))
  )
    throw new WebviewError("INVALID_OPTIONS");
  return handle(await call<PageInfo>("create_page", { options, reuse }));
}

export class WebviewPage {
  private readonly lifetime = new AbortController();
  private readonly resources = new Set<Release>();
  // Retain only registrations that may still deliver a resource after disposal.
  private readonly pending = new Set<Promise<unknown>>();
  private cleanup?: Promise<void>;
  private last?: Readonly<PageInfo>;
  get disposed() {
    return this.lifetime.signal.aborted;
  }
  private check() {
    if (this.disposed) throw new WebviewError("HANDLE_DISPOSED");
    if (this.state === "closing") throw new WebviewError("PAGE_CLOSING");
    if (this.state === "closed") throw new WebviewError("PAGE_CLOSED");
  }
  /** Release this handle only. Other handles remain usable. */
  dispose() {
    if (this.cleanup) return this.cleanup;
    this.last = this.info;
    this.cleanup = Promise.resolve().then(async () => {
      const results = await Promise.allSettled([
        ...this.pending,
        ...Array.from(this.resources, (release) => release()),
      ]);
      const errors = results
        .filter((r) => r.status === "rejected")
        .map((r) => r.reason);
      if (errors.length)
        throw new AggregateError(errors, "Failed to dispose page resources");
    });
    this.lifetime.abort();
    return this.cleanup;
  }
  private register<T>(
    start: () => Promise<T>,
    release: (value: T) => Promise<void>,
  ): Promise<T> {
    try {
      this.check();
    } catch (e) {
      return Promise.reject(e);
    }
    const task = start();
    const cleanup = task.then(
      async (value) => {
        if (this.disposed || this.state === "closed") await release(value);
      },
      () => {},
    );
    this.pending.add(cleanup);
    const done = () => this.pending.delete(cleanup);
    cleanup.then(done, done);
    return task.then((value) => {
      this.check();
      return value;
    });
  }
  private own(start: () => Promise<Release>) {
    return this.register(
      async () => {
        const off = await start();
        let result: Promise<void> | undefined;
        const release = () =>
          (result ??= off().then(
            () => {
              this.resources.delete(release);
            },
            (e) => {
              result = undefined;
              throw e;
            },
          ));
        this.resources.add(release);
        return release;
      },
      (release) => release(),
    );
  }
  /** @internal */
  attach(element: HTMLElement, mode: DisplayMode, replace?: string, backend: PreviewBackend = "auto") {
    return this.register(
      async () => {
        const mount = await attach(this, element, mode, backend, replace);
        if (slots.has(mount.token)) this.resources.add(mount.unmount);
        return mount;
      },
      (mount) => mount.unmount(),
    );
  }
  /** @internal */
  forget(release: Release) {
    this.resources.delete(release);
  }

  /** @internal */
  constructor(private readonly shared: Shared) {}
  get info(): Readonly<PageInfo> {
    return this.last ?? this.shared.info;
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
  once<K extends EventName>(type: K, handler: EventHandler<K>) {
    const off: Promise<Release> = this.subscribe(
      type, handler, async () => (await off)(),
    );
    return off;
  }
  on<K extends EventName>(type: K, handler: EventHandler<K>) {
    return this.subscribe(type, handler);
  }
  private subscribe<K extends EventName>(type: K, handler: EventHandler<K>, once?: Release) {
    return this.own(() =>
      listen(
        type,
        async (event) => {
          if (this.disposed) return;
          if (!type.startsWith("before")) return handler(event as EventOf<K>);
          let cancel!: () => void;
          const cancelled = new Promise<void>((resolve) => {
            cancel = resolve;
          });
          this.lifetime.signal.addEventListener("abort", cancel);
          try {
            return await Promise.race([handler(event as EventOf<K>), cancelled]);
          } finally {
            this.lifetime.signal.removeEventListener("abort", cancel);
          }
        },
        this.info.generation,
        once,
      ),
    );
  }
  mount(element: HTMLElement, options: MountOptions = {}) {
    return this.attach(element, options.displayMode ?? "auto", undefined, options.previewBackend);
  }
  get generation() {
    return this.info.generation;
  }
  get nativeCreated() {
    return this.info.nativeCreated;
  }
  get nativeGeneration() {
    return this.info.nativeGeneration;
  }
  get documentId() {
    return this.info.documentId;
  }
  get canGoBack() {
    return this.info.canGoBack;
  }
  get canGoForward() {
    return this.info.canGoForward;
  }
  private get identity() {
    return { id: this.id, generation: this.info.generation, clientId };
  }
  private async bounded<T>(
    options: WaitOptions,
    run: (signal: AbortSignal) => Promise<T>,
  ): Promise<T> {
    this.check();
    const timeout = options.timeout ?? 30000;
    if (!Number.isSafeInteger(timeout) || timeout <= 0 || timeout > 2147483647)
      throw new WebviewError("INVALID_OPTIONS");
    const controller = new AbortController();
    const abort = () => controller.abort(new WebviewError("ABORTED"));
    const dispose = () => controller.abort(new WebviewError("HANDLE_DISPOSED"));
    if (options.signal?.aborted) throw new WebviewError("ABORTED");
    options.signal?.addEventListener("abort", abort);
    this.lifetime.signal.addEventListener("abort", dispose);
    const timer = setTimeout(
      () => controller.abort(new WebviewError("TIMEOUT")),
      timeout,
    );
    try {
      const cancelled = new Promise<never>((_, reject) =>
        controller.signal.addEventListener("abort", () =>
          reject(controller.signal.reason),
        ),
      );
      return await Promise.race([run(controller.signal), cancelled]);
    } finally {
      clearTimeout(timer);
      options.signal?.removeEventListener("abort", abort);
      this.lifetime.signal.removeEventListener("abort", dispose);
    }
  }
  private lease(token: string, signal: AbortSignal, documentId?: string, polling = false) {
    return this.own(async () => {
      const params = { ...this.identity, token };
      const info = await call<PageInfo>("acquire_page", {
        ...params,
        documentId,
      });
      if (info) apply(info);
      const release = () => call("release_page", { ...params, polling });
      if (signal.aborted && !this.disposed) {
        await release();
        throw signal.reason;
      }
      return release;
    });
  }
  acquire(options: WaitOptions = {}): Promise<Release> {
    return this.bounded(options, (signal) =>
      this.lease(crypto.randomUUID(), signal),
    );
  }
  addInitScript(script: InitScript) {
    return this.own(async () => {
      validatePolicy(script);
      const key = await call<number>("init_script", {
        ...this.identity,
        script,
      });
      return () => call("init_script", { ...this.identity, key });
    });
  }
  onMessage(name: string, fn: (message: PageMessage) => void) {
    if (!this.info.messagingEnabled)
      return Promise.reject(
        new WebviewError(this.disposed ? "HANDLE_DISPOSED" : "BRIDGE_DISABLED"),
      );
    return this.on("message", (event) => {
      if (event.name === name && event.message) return fn(event.message);
    });
  }
  private observe<T>(
    signal: AbortSignal,
    read: () => T | undefined,
    reply?: Promise<T>,
    terminalEvent?: EventName,
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const done = () => {
        watchers.delete(update);
        signal.removeEventListener("abort", abort);
      };
      const fail = (e: unknown) => {
        done();
        reject(e);
      };
      const abort = () => fail(signal.reason);
      const update = () => {
        try {
          if (signal.aborted) return abort();
          if (this.state === "closing" ||
              (this.state === "closed" && terminalEvent === "closed") ||
              (this.state === "crashed" && terminalEvent === "crashed")) return;
          this.check();
          if (this.state === "crashed")
            throw new WebviewError("NATIVE_CRASHED");
          const result = read();
          if (result !== undefined) {
            done();
            resolve(result);
          }
        } catch (e) {
          fail(e);
        }
      };
      watchers.add(update);
      signal.addEventListener("abort", abort);
      reply?.then((value) => {
        done();
        resolve(value);
      }, fail);
      update();
    });
  }
  private ready(
    state: LoadState,
    signal: AbortSignal,
    documentId?: string,
    navigationId = this.info.navigationId,
  ) {
    if (!stages.includes(state))
      return Promise.reject(new WebviewError("INVALID_OPTIONS"));
    const native = this.info.nativeGeneration;
    return this.observe(signal, () => {
      const info = this.info;
      if (documentId !== undefined && info.documentId !== documentId)
        throw new WebviewError("DOCUMENT_CHANGED");
      if (
        navigationId &&
        info.navigationId &&
        info.navigationId !== navigationId
      )
        throw new WebviewError("NAVIGATION_SUPERSEDED");
      if (info.loadError) throw new WebviewError(info.loadError);
      if (!info.nativeCreated) {
        if (info.preloading && !native) return;
        throw new WebviewError("NATIVE_UNAVAILABLE");
      }
      navigationId ??= info.navigationId;
      if (navigationId !== info.navigationId)
        throw new WebviewError("NAVIGATION_SUPERSEDED");
      if (
        info.documentId &&
        navigationId &&
        info.loadState &&
        stages.indexOf(info.loadState) >= stages.indexOf(state)
      ) {
        return {
          documentId: info.documentId,
          navigationId,
          url: info.currentUrl,
        };
      }
    });
  }
  waitForEvent<K extends EventName>(
    type: K,
    options: WaitOptions & { filter?: (event: EventOf<K>) => boolean } = {},
  ): Promise<EventOf<K>> {
    return this.bounded(options, async (signal) => {
      const hook = type.startsWith("before");
      const { listener, reply } = eventWait(type, this.generation, options.filter);
      try {
        if (hook) await hooks();
        return await this.observe(signal, () => undefined, reply, type);
      } finally {
        listeners.delete(listener);
        if (hook) await hooks();
      }
    });
  }
  waitForURL(target: string | RegExp, options: WaitOptions = {}): Promise<string> {
    const pattern = target instanceof RegExp ? new RegExp(target) : undefined;
    return this.bounded(options, (signal) => this.observe(signal, () => {
      const url = this.url;
      if (!this.documentId) return;
      if (pattern) {
        pattern.lastIndex = 0;
        if (pattern.test(url)) return url;
      } else if (url === target) return url;
    }));
  }
  waitForFunction(fn: () => unknown): Promise<void>;
  waitForFunction<A extends JsonValue[]>(
    fn: (...args: A) => unknown,
    args: A,
    options?: DocumentOptions,
  ): Promise<void>;
  async waitForFunction(
    fn: (...args: never[]) => unknown,
    args: JsonValue[] = [],
    options: DocumentOptions = {},
  ): Promise<void> {
    this.check();
    validate(args);
    const token = crypto.randomUUID();
    const source = waitSource(fn, token, options.timeout ?? 30000);
    const matched = await this.execute({ evaluate: { source, args } }, options, token);
    if (!matched) throw new WebviewError("TIMEOUT");
  }
  async waitForSelector(
    selector: string,
    { state = "visible", ...options }: DocumentOptions & { state?: SelectorState } = {},
  ): Promise<void> {
    if (!["attached", "detached", "visible", "hidden"].includes(state))
      throw new WebviewError("INVALID_OPTIONS");
    await this.waitForFunction(selectorMatches, [selector, state], options);
  }
  waitForLoadState(
    state: LoadState,
    options: DocumentOptions = {},
  ): Promise<NavigationResult> {
    return this.bounded(options, (signal) =>
      this.ready(state, signal, options.documentId),
    );
  }
  private async execute(
    action: object,
    options: DocumentOptions,
    pollToken?: string,
  ): Promise<JsonValue> {
    return this.bounded(options, async (signal) => {
      const send = "send" in action;
      const token = pollToken ?? crypto.randomUUID();
      const requested =
        options.documentId ?? (send ? this.info.documentId : undefined);
      if (send && !requested) throw new WebviewError("NATIVE_UNAVAILABLE");
      const release = await this.lease(token, signal, requested ?? undefined, !!pollToken);
      try {
        const documentId = send
          ? requested!
          : (await this.ready("dom-ready", signal, requested ?? undefined))
              .documentId;
        signal.throwIfAborted();
        this.check();
        type Response = { result: JsonValue; error?: string; message?: string };
        const reply = new Promise<JsonValue>((resolve, reject) => {
          const channel = new Channel<Response>((r) =>
            r.error
              ? reject(
                  new WebviewError(r.error, r.message ?? r.error, "dispatched"),
                )
              : resolve(r.result),
          );
          call("dispatch_script", {
            ...this.identity,
            documentId,
            token,
            action,
            channel,
          }).then(() => {
            if ("eval" in action) resolve(null);
          }, reject);
        });
        return await this.observe(
          signal,
          () => {
            if (this.info.documentId !== documentId)
              throw new WebviewError("DOCUMENT_CHANGED");
            return undefined;
          },
          reply,
        );
      } finally {
        await release();
      }
    });
  }
  async evaluate<A extends JsonValue[], R extends JsonValue>(
    fn: (...args: A) => R | Promise<R>,
    args: A,
    options: DocumentOptions = {},
  ): Promise<R> {
    this.check();
    validate(args);
    return (await this.execute(
      { evaluate: { source: Function.prototype.toString.call(fn), args } },
      options,
    )) as R;
  }
  private cookieTarget(documentId = this.documentId) {
    this.check();
    if (!documentId) throw new WebviewError("NATIVE_UNAVAILABLE");
    return { id: this.id, generation: this.generation, documentId };
  }
  /** Native cookies matching the current document, excluding HttpOnly. */
  async listCookies(options: { documentId?: string } = {}) {
    return call<PageCookie[]>("list_cookies", this.cookieTarget(options.documentId));
  }
  /** Return the longest matching visible path, or null if absent. */
  async getCookie(key: string | CookieKey, options: { documentId?: string } = {}) {
    const { name, domain, path }: CookieKey = typeof key === "string" ? { name: key } : key;
    return call<PageCookie | null>("get_cookie", {
      ...this.cookieTarget(options.documentId),
      key: { name, domain, path },
    });
  }
  async setCookie(cookie: PageCookie, options: { documentId?: string } = {}) {
    return call("set_cookie", { ...this.cookieTarget(options.documentId), cookie });
  }
  async deleteCookie(key: CookieKey, options: { documentId?: string } = {}) {
    const { name, domain, path } = key;
    return call("delete_cookie", {
      ...this.cookieTarget(options.documentId),
      key: { name, domain, path },
    });
  }
  /** Clear all sites' cookies in the live profile, including shared windows. */
  async clearProfileCookies(): Promise<void> {
    this.check();
    await call("clear_profile_cookies", this.identity);
  }
  async eval(source: string, options: DocumentOptions = {}) {
    await this.execute({ eval: source }, options);
  }
  async send(name: string, payload: JsonValue, options: DocumentOptions = {}) {
    this.check();
    if (!this.info.messagingEnabled) throw new WebviewError("BRIDGE_DISABLED");
    validate(payload);
    await this.execute({ send: { name, payload } }, options);
  }
  readonly history = historyFor(() => {
    this.check();
    return { id: this.id, generation: this.generation };
  }, apply);

  private async dispatch(action: ReturnType<typeof actionFor> | "stop") {
    this.check();
    const info = await call<PageInfo>("navigate_page", { ...this.identity, action });
    if (info) apply(info);
    return info;
  }
  go(target: NavigationTarget): Promise<void>;
  go(target: NavigationTarget, options: NavigationOptions): Promise<NavigationResult>;
  go(target: NavigationTarget, options?: NavigationOptions): Promise<NavigationResult | void>;
  async go(target: NavigationTarget, options?: NavigationOptions): Promise<NavigationResult | void> {
    this.check();
    const action = actionFor(target, this.id, this.generation);
    if (!options) {
      await this.dispatch(action);
      return;
    }
    if (!stages.includes(options.waitUntil))
      throw new WebviewError("INVALID_OPTIONS");
    return this.bounded(options, async (signal) => {
      const info = await this.dispatch(action);
      return this.ready(options.waitUntil, signal, undefined, info.navigationId);
    });
  }
  navigate(url: string): Promise<void>;
  navigate(url: string, options: NavigationOptions): Promise<NavigationResult>;
  navigate(url: string, options?: NavigationOptions) {
    return this.go(url, options);
  }
  back(): Promise<void>;
  back(options: NavigationOptions): Promise<NavigationResult>;
  back(options?: NavigationOptions) {
    return this.go(-1, options);
  }
  forward(): Promise<void>;
  forward(options: NavigationOptions): Promise<NavigationResult>;
  forward(options?: NavigationOptions) {
    return this.go(1, options);
  }
  reload(): Promise<void>;
  reload(options: NavigationOptions): Promise<NavigationResult>;
  reload(options?: NavigationOptions) {
    return this.go(0, options);
  }
  async stop() {
    await this.dispatch("stop");
  }
  private async manageNative(action: "release" | "recover") {
    this.check();
    apply(await call<PageInfo>("manage_native", { ...this.identity, action }));
  }
  releaseNative() {
    return this.manageNative("release");
  }
  recover() {
    return this.manageNative("recover");
  }
  private async control<T = void>(action: string | { setMuted: boolean } | { setZoomFactor: number }) {
    this.check();
    return call<T>("control_page", { ...this.identity, action });
  }
  getZoomFactor() {
    return this.control<number>("getZoomFactor");
  }
  async setZoomFactor(factor: number) {
    if (!Number.isFinite(factor) || factor <= 0) throw new WebviewError("INVALID_OPTIONS");
    await this.control({ setZoomFactor: factor });
  }
  isMuted() {
    return this.control<boolean>("isMuted");
  }
  setMuted(muted: boolean) {
    return this.control({ setMuted: muted });
  }
  focus() {
    return this.control("focus");
  }
  async screenshot({ format = "png", quality }: ScreenshotOptions = {}) {
    this.check();
    if (!["png", "jpeg"].includes(format) || (quality !== undefined &&
        (format !== "jpeg" || !Number.isInteger(quality) || quality < 0 || quality > 100)))
      throw new WebviewError("INVALID_OPTIONS");
    return new Uint8Array(await call<ArrayBuffer>("screenshot", {
      ...this.identity, format, quality,
    }));
  }
  /** Clear selected data for all sites in the live profile, including shared windows. */
  async clearBrowsingData({ types }: { types: readonly BrowsingDataType[] }) {
    this.check();
    if (!types?.length) throw new WebviewError("INVALID_OPTIONS");
    await call("clear_browsing_data", { ...this.identity, types });
  }
  /** Close the shared logical page in all windows. */
  close() {
    if (this.disposed)
      return Promise.reject(new WebviewError("HANDLE_DISPOSED"));
    if (this.state === "closed") return Promise.resolve();
    return (this.shared.closing ??= call("close_page", {
      id: this.id,
      generation: this.info.generation,
    })
      .then(() => {
        apply({
          ...this.shared.info,
          state: "closed",
          active: null,
          revision: this.shared.info.revision + 1,
        });
      })
      .catch((e) => {
        this.shared.closing = undefined;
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
  backend: PreviewBackend,
  replace?: string,
) {
  if (!element?.isConnected || element.ownerDocument !== document)
    throw new WebviewError("CONTAINER_INVALID");
  if (occupied.has(element)) throw new WebviewError("CONTAINER_OCCUPIED");
  if (page.state === "closed") throw new WebviewError("PAGE_CLOSED");
  if (!["auto", "texture", "jpeg"].includes(backend))
    throw new WebviewError("INVALID_PREVIEW_BACKEND");
  if (mode === "preview" && backend === "texture" && !textureAvailable())
    throw new WebviewError("TEXTURE_UNAVAILABLE");
  const mount = new WebviewMount(page, element, mode, backend);
  occupied.set(element, mount);
  slots.set(mount.token, mount);
  monitor();
  try {
    const info = await call<PageInfo>("mount_page", {
      id: page.id,
      generation: page.info.generation,
      clientId,
      token: mount.token,
      layout: previewLayout(element, backend),
      replace,
    });
    if (replace) slots.get(replace)?.release();
    apply(info);
    if (mode === "preview" && backend === "texture") {
      try {
        await mount.ready();
      } catch (error) {
        await mount.unmount();
        throw error;
      }
    }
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
    readonly previewBackend: PreviewBackend = "auto",
  ) {}
  /** @internal */
  ready() {
    return this.surface?.ready;
  }
  get activePreviewBackend() {
    return this.surface?.activeBackend ?? null;
  }
  /** @internal */
  setCursor(cursor: string) {
    this.surface?.setCursor(cursor);
  }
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
    if (this.surface || this.releasing || this.page.disposed) return;
    if (!this.element.isConnected) {
      void this.unmount().catch((e) => report(this.page.info, e));
      return;
    }
    this.surface = new Surface(this.page.id, this.token, (e) => {
      if (this.active) report(this.page.info, e);
    }, this.previewBackend);
    this.surface.start(this.element, this.mode === "preview");
  }
  /** @internal */
  pause() {
    this.surface?.dispose();
    this.surface = undefined;
  }
  /** @internal */
  release() {
    this.page.forget(this.unmount);
    this.pause();
    slots.delete(this.token);
    if (occupied.get(this.element) === this) occupied.delete(this.element);
    if (!slots.size) {
      observer?.disconnect();
      observer = undefined;
    }
  }
  async moveTo(element: HTMLElement) {
    if (this.page.disposed) throw new WebviewError("HANDLE_DISPOSED");
    if (!this.active) throw new WebviewError("INACTIVE_MOUNT");
    if (element === this.element) return this;
    return this.page.attach(element, this.mode, this.token, this.previewBackend);
  }
  async setDisplayMode(mode: DisplayMode) {
    if (this.page.disposed) throw new WebviewError("HANDLE_DISPOSED");
    if (!this.surface) throw new WebviewError("INACTIVE_MOUNT");
    await this.surface.force(mode === "preview");
    this.mode = mode;
  }
  unmount = () => {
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
  };
}
