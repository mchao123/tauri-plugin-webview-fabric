import { call, WebviewError } from "./bridge.js";
import { TexturePreview, textureAvailable } from "./texturePreview.js";
export { textureAvailable };
import { PreviewMotion, PreviewQuality } from "./previewMotion.js";

type ForwardedMouseEvent = {
  type: "move" | "down" | "up" | "cancel" | "leave" | "wheel";
  x: number;
  y: number;
  button: number;
  buttons: number;
  detail: number;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  deltaX?: number;
  deltaY?: number;
};

type ForwardedKeyboardEvent = {
  type: "keyDown" | "keyUp" | "imeSetComposition" | "insertText";
  key?: string;
  code?: string;
  keyCode?: number;
  location?: number;
  repeat?: boolean;
  text?: string;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  metaKey?: boolean;
};

type ForwardedInput =
  | { kind: "mouse"; event: ForwardedMouseEvent }
  | { kind: "keyboard"; event: ForwardedKeyboardEvent };

const PREVIEW_REFRESH_IDLE_MS = 32;
const PREVIEW_REFRESH_STATIC_MS = 250;
const PREVIEW_MOTION_MS = 160;
const PREVIEW_MAX_PENDING = 2;
const fromBase64 = (Uint8Array as Uint8ArrayConstructor & {
  fromBase64?: (text: string) => Uint8Array<ArrayBuffer>;
}).fromBase64;
const base64Text = new TextDecoder();
const PREVIEW_MIN_INTERVAL_MS = 10;
const MOTION_TIMEOUT_MS = 600;
const MOTION_RETRY_MS = 5000;
const FORWARDING_ACTIVITY_MS = 80;
const FORWARDED_INPUT_EVENTS = new WeakSet<Event>();

function samePreview(previous: Uint8Array | null, current: Uint8Array) {
  if (!previous || previous.length !== current.length) return false;
  for (let i = 0; i < current.length; i++) {
    if (previous[i] !== current[i]) return false;
  }
  return true;
}

function resolveRadius(value: string, size: number) {
  if (value.endsWith("%")) return (parseFloat(value) * size) / 100;
  if (value.endsWith("px")) return parseFloat(value);

  const reference = document.createElement("div");
  reference.style.cssText = "position:fixed;visibility:hidden;contain:strict";
  reference.style.width = `${size}px`;
  const probe = reference.appendChild(document.createElement("div"));
  probe.style.width = value;
  document.body.append(reference);
  const pixels = parseFloat(getComputedStyle(probe).width);
  reference.remove();
  return pixels;
}

function cornerRadiiFor(container: HTMLElement, rect: DOMRect) {
  const style = getComputedStyle(container);
  return [
    style.borderTopLeftRadius,
    style.borderTopRightRadius,
    style.borderBottomRightRadius,
    style.borderBottomLeftRadius,
  ].map((radius) => {
    let depth = 0;
    for (let index = 0; index < radius.length; index++) {
      const character = radius[index];
      if (character === "(") depth++;
      if (character === ")") depth--;
      if (character === " " && depth === 0) {
        return [
          resolveRadius(radius.slice(0, index), rect.width),
          resolveRadius(radius.slice(index + 1), rect.height),
        ];
      }
    }
    return [
      resolveRadius(radius, rect.width),
      resolveRadius(radius, rect.height),
    ];
  });
}

function webviewBounds({ x, y, width, height }: DOMRect) {
  const scale = window.devicePixelRatio;
  const round = (value: number) => Math.round(value * scale) / scale;
  return {
    x: round(x),
    y: round(y),
    width: round(width),
    height: round(height),
  };
}

function previewClip(
  container: HTMLElement,
  rect: DOMRect,
  { width, height }: ReturnType<typeof webviewBounds>,
) {
  const radii = cornerRadiiFor(container, rect);
  if (radii.every(([x, y]) => x <= 0 || y <= 0)) return "none";

  const [[tlx, tly], [trx, try_], [brx, bry], [blx, bly]] = radii;
  const scale = Math.min(
    1,
    width / (tlx + trx),
    width / (blx + brx),
    height / (tly + bly),
    height / (try_ + bry),
  );
  const outset = 1 / window.devicePixelRatio;
  const rounded = radii.map(([x, y]) =>
    x > 0 && y > 0 ? [x * scale + outset, y * scale + outset] : [0, 0],
  );
  const horizontal = rounded.map(([x]) => `${x}px`).join(" ");
  const vertical = rounded.map(([, y]) => `${y}px`).join(" ");
  return `inset(${-outset}px round ${horizontal} / ${vertical})`;
}

export type Presentation = "native" | "preview" | "hidden";
export type PreviewBackend = "auto" | "texture" | "jpeg";

export function previewLayout(element: HTMLElement, backend: PreviewBackend) {
  return {
    ...layoutFor(element, "preview"),
    texture: backend === "texture" || (backend === "auto" && textureAvailable()),
  };
}
export function layoutFor(element: HTMLElement, presentation: Presentation) {
  const rect = element.getBoundingClientRect();
  const bounds = webviewBounds(rect);
  if (
    !element.isConnected ||
    !bounds.width ||
    !bounds.height ||
    document.hidden ||
    presentation === "hidden"
  )
    return {
      x: -2,
      y: 0,
      width: 1,
      height: 1,
      presentation: "hidden" as const,
    };
  return {
    ...bounds,
    presentation,
    cornerRadii:
      presentation === "native" ? cornerRadiiFor(element, rect) : undefined,
  };
}

export class Surface {
  constructor(
    private readonly id: string,
    private readonly token: string,
    private readonly report: (reason: unknown) => void,
    private readonly backend: PreviewBackend = "auto",
  ) {}
  private texture?: TexturePreview;
  private video?: HTMLVideoElement;
  private textureFailed = false;
  private nativeCaptureFailed = false;
  activeBackend: "jpeg" | "texture" | null = null;
  ready?: Promise<void>;
  private invoke<T = void>(command: string, args: Record<string, unknown>) {
    return call<T>(command, { ...args, token: this.token });
  }
  presentation: Presentation = "hidden";
  private forced = false;
  private observed = true;
  private closing = false;
  async force(value: boolean) {
    if (value && this.backend === "texture" && !textureAvailable())
      throw new WebviewError("TEXTURE_UNAVAILABLE");
    const previous = this.forced;
    this.forced = value;
    this.textureFailed = false;
    this._isObscured = this.forced || this.observed;
    this.resetPreviewRate();
    try {
      await this.sync();
    } catch (error) {
      this.forced = previous;
      this._isObscured = previous || this.observed;
      this.updateBounds();
      throw error;
    }
  }
  private visibility = () => this.syncVisibility();

  private syncVisibility() {
    if (!this.previewInView && this.previewMode) this.stopMotion();
    this._isObscured = this.forced || this.observed;
    this.resetPreviewRate();
    void this.updateBounds();
  }

  private container: HTMLElement | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private pollTimer: number | null = null;
  private preview: HTMLCanvasElement | null = null;
  private previewLayer: HTMLDivElement | null = null;
  private nextPreviewAt = 0;
  private previewInterval = PREVIEW_REFRESH_IDLE_MS;
  private previewBytes: Uint8Array | null = null;
  private previewMode: "full" | "motion" | "still" | null = null;
  private quality = new PreviewQuality();
  private motionLayer: PreviewMotion | null = null;
  private motionDeadline = 0;
  private motionRetryAt = 0;
  private previewInView = false;
  private layerObserver: MutationObserver | null = null;
  private visibilityObserver: IntersectionObserver | null = null;
  private pendingPreviews = 0;
  private requestedFrame = 0;
  private displayedFrame = 0;
  private previewActiveUntil = 0;
  private pendingPointerMove: ForwardedMouseEvent | null = null;
  private pointerMoveFrame: number | null = null;
  private pendingForwardedMove: ForwardedInput | null = null;
  private forwardedInputQueue: ForwardedInput[] = [];
  private forwardingInputBusy = false;
  private lastForwardedClickAt = 0;
  private lastForwardedClickX = 0;
  private lastForwardedClickY = 0;
  private forwardedClickCount = 0;
  private forwardedPointerId: number | null = null;
  private forwardedPointerInside = false;
  private forwardedFocus = false;
  private forwardedComposing = false;
  private lastRect: DOMRect | null = null;
  private lastBorderRadius = "";
  private lastPixelRatio = 0;

  private _isDestroyed = false;
  private restoreIsolation?: () => void;
  private containerPositionOverride: {
    container: HTMLElement;
    value: string;
    priority: string;
    appliedPriority: string;
  } | null = null;
  private mountRevision = 0;
  private _isObscured = false;
  private known = false;

  private _isUpdatingBounds = false;
  private _needsUpdateBounds = false;
  private setForwardingListeners(enabled: boolean) {
    const set = <K extends keyof WindowEventMap>(
      type: K,
      listener: (event: WindowEventMap[K]) => void,
    ) => {
      if (enabled) {
        const options =
          type === "wheel" ? { capture: true, passive: false } : true;
        window.addEventListener(type, listener as EventListener, options);
      } else {
        window.removeEventListener(type, listener as EventListener, true);
      }
    };

    set("pointermove", this.handlePointerMove);
    set("pointerdown", this.handlePointerDown);
    set("pointerup", this.handlePointerUp);
    set("pointercancel", this.handlePointerCancel);
    set("pointerleave", this.handlePointerLeave);
    set("wheel", this.handleWheel);
    set("click", this.handleClick);
    set("dblclick", this.handleClick);
    set("contextmenu", this.handleContextMenu);
    set("keydown", this.handleKeyDown);
    set("keyup", this.handleKeyUp);
    set("compositionstart", this.handleCompositionStart);
    set("compositionupdate", this.handleCompositionUpdate);
    set("compositionend", this.handleCompositionEnd);
    set("paste", this.handlePaste);
  }

  start(target: HTMLElement, forced: boolean) {
    this.forced = forced;
    document.addEventListener("visibilitychange", this.visibility);

    ++this.mountRevision;
    this.container = target;
    this.ensureContainerPosition(target);
    // Confine the preview's high z-index to this mount, below external overlays.
    if (getComputedStyle(target).isolation === "auto") {
      const value = target.style.getPropertyValue("isolation");
      const priority = target.style.getPropertyPriority("isolation");
      target.style.setProperty("isolation", "isolate", "important");
      this.restoreIsolation = () => {
        if (
          target.style.getPropertyValue("isolation") === "isolate" &&
          target.style.getPropertyPriority("isolation") === "important"
        )
          target.style.setProperty("isolation", value, priority);
      };
    }
    this.lastRect = null;
    this.observeVisibility(target);

    this.resizeObserver = new ResizeObserver(() => this.updateBounds());
    this.resizeObserver.observe(this.container);

    this.startAutoUpdate();
    this.ready = this.sync();
    this.ready.catch(e => { if (!this.closing) this.report(e); });
  }

  private ensureContainerPosition(container: HTMLElement) {
    if (getComputedStyle(container).position !== "static") return;

    const value = container.style.getPropertyValue("position");
    const priority = container.style.getPropertyPriority("position");
    container.style.setProperty("position", "relative");
    if (getComputedStyle(container).position === "static") {
      container.style.setProperty("position", "relative", "important");
    }

    this.containerPositionOverride = {
      container,
      value,
      priority,
      appliedPriority: container.style.getPropertyPriority("position"),
    };
  }

  private restoreContainerPosition(container: HTMLElement) {
    const override = this.containerPositionOverride;
    if (!override || override.container !== container) return;

    if (
      container.style.getPropertyValue("position") === "relative" &&
      container.style.getPropertyPriority("position") ===
        override.appliedPriority
    ) {
      if (override.value) {
        container.style.setProperty(
          "position",
          override.value,
          override.priority,
        );
      } else {
        container.style.removeProperty("position");
      }
    }
    this.containerPositionOverride = null;
  }

  private startAutoUpdate() {
    const loop = () => {
      if (this._isDestroyed || !this.container) return;

      const rect = this.container.getBoundingClientRect();
      const borderRadius = getComputedStyle(this.container).borderRadius;
      const pixelRatio = window.devicePixelRatio;
      const sizeChanged =
        rect.width !== this.lastRect?.width ||
        rect.height !== this.lastRect?.height ||
        pixelRatio !== this.lastPixelRatio;
      const hasChanged =
        sizeChanged ||
        rect.x !== this.lastRect?.x ||
        rect.y !== this.lastRect?.y ||
        borderRadius !== this.lastBorderRadius;

      if (hasChanged) {
        if (sizeChanged) this.quality = new PreviewQuality();
        this.resetPreviewRate();
        this.lastRect = rect;
        this.lastBorderRadius = borderRadius;
        this.lastPixelRatio = pixelRatio;
        this.updateBounds();
      }
      if (
        this.presentation === "preview" &&
        this.activeBackend === "jpeg" &&
        this._isObscured &&
        this.previewInView &&
        !document.hidden &&
        !this._isUpdatingBounds &&
        !this.closing &&
        rect.width &&
        rect.height &&
        this.container.isConnected
      ) {
        if (performance.now() >= this.nextPreviewAt)
          void this.refreshPreview(this.container);
      }
      this.pollTimer = requestAnimationFrame(loop);
    };
    this.pollTimer = requestAnimationFrame(loop);
  }

  private observeVisibility(container: HTMLElement) {
    // Observe the top layer within the isolated mount so only external overlays cover it.
    const layer = document.createElement("div");
    layer.style.cssText =
      "position:absolute;inset:0;overflow:clip;border-radius:inherit;z-index:2147483647;user-select:none;touch-action:none;cursor:default;";
    container.append(layer);
    this.previewLayer = layer;
    // Equal z-indices use DOM order. Restore the layer after a framework replaces children.
    this.layerObserver = new MutationObserver(() => {
      if (this.previewLayer === layer && container.lastElementChild !== layer)
        container.append(layer);
    });
    this.layerObserver.observe(container, { childList: true });

    const trackVisibility = "isVisible" in IntersectionObserverEntry.prototype;
    this.observed = true;
    this._isObscured = true;
    const options = {
      threshold: [0, 1],
      trackVisibility,
      delay: trackVisibility ? 100 : 0,
    };
    this.visibilityObserver = new IntersectionObserver((entries) => {
      if (layer !== this.previewLayer) return;

      const entry = entries[entries.length - 1] as IntersectionObserverEntry & {
        isVisible?: boolean;
      };
      this.known = true;
      this.previewInView = entry.isIntersecting;
      this.observed = entry.isVisible === false || entry.intersectionRatio < 1;
      this.syncVisibility();
    }, options);
    this.visibilityObserver.observe(layer);
  }

  private stopAutoUpdate() {
    this.previewInView = false;
    this.layerObserver?.disconnect();
    this.layerObserver = null;
    this.visibilityObserver?.disconnect();
    this.visibilityObserver = null;
    this.previewLayer?.remove();
    this.previewLayer = null;
    this.clearPreview();
    if (this.pollTimer !== null) {
      cancelAnimationFrame(this.pollTimer);
      this.pollTimer = null;
    }
  }

  private stopMotion() {
    void this.invoke("capture_frame", { id: this.id, mode: "stop" }).catch(
      () => {
        // The child may already have closed or moved to another window.
      },
    );
  }

  private clearPreview() {
    if (this.closing || this.presentation === "hidden") {
      this.texture?.dispose();
      this.texture = undefined;
    }
    this.activeBackend = null;
    this.textureFailed = false;
    if (!this._isDestroyed && this.preview) {
      this.stopMotion();
    }
    if (this.previewLayer) this.previewLayer.style.cursor = "default";
    this.preview?.remove();
    if (this.pointerMoveFrame !== null)
      cancelAnimationFrame(this.pointerMoveFrame);
    this.pointerMoveFrame = null;
    this.pendingPointerMove = null;
    this.pendingForwardedMove = null;
    this.forwardedInputQueue = [];
    this.preview = null;
    this.quality = new PreviewQuality();
    this.resetPreviewRate();
    this.forwardedPointerId = null;
    this.forwardedPointerInside = false;
    this.forwardedFocus = false;
    this.forwardedComposing = false;
  }

  private resetPreviewRate() {
    this.displayedFrame = this.requestedFrame;
    this.motionLayer?.dispose();
    this.motionLayer = null;
    this.previewMode = null;
    this.previewActiveUntil = 0;
    this.previewBytes = null;
    this.previewInterval = PREVIEW_REFRESH_IDLE_MS;
    this.nextPreviewAt = 0;
  }

  private boostPreview(duration: number) {
    const now = performance.now();
    if (now >= this.previewActiveUntil) this.nextPreviewAt = 0;
    this.previewActiveUntil = Math.max(this.previewActiveUntil, now + duration);
    this.previewInterval = PREVIEW_REFRESH_IDLE_MS;
  }

  private isForwardingPoint(event: MouseEvent) {
    if (
      !this.isPreviewTarget(event) ||
      !this._isObscured ||
      this.closing ||
      !this.container?.isConnected
    )
      return false;
    const rect = this.container.getBoundingClientRect();
    return (
      rect.width > 0 &&
      rect.height > 0 &&
      event.clientX >= rect.left &&
      event.clientX < rect.right &&
      event.clientY >= rect.top &&
      event.clientY < rect.bottom
    );
  }

  private isPreviewTarget(event: Event) {
    return (
      !!this.previewLayer && event.composedPath().includes(this.previewLayer)
    );
  }

  private consumeForwardedEvent(event: Event) {
    if (FORWARDED_INPUT_EVENTS.has(event)) return false;
    FORWARDED_INPUT_EVENTS.add(event);
    event.preventDefault();
    event.stopPropagation();
    return true;
  }

  private dispatchHostEvent(
    type: "pointerdown" | "click",
    source: PointerEvent,
    detail = source.detail,
  ) {
    const mouse = {
      bubbles: true,
      cancelable: true,
      composed: true,
      view: window,
      detail,
      screenX: source.screenX,
      screenY: source.screenY,
      clientX: source.clientX,
      clientY: source.clientY,
      button: source.button,
      buttons: source.buttons,
      ctrlKey: source.ctrlKey,
      shiftKey: source.shiftKey,
      altKey: source.altKey,
      metaKey: source.metaKey,
    };
    const event =
      type === "pointerdown"
        ? new PointerEvent(type, {
            ...mouse,
            pointerId: source.pointerId,
            pointerType: source.pointerType,
            isPrimary: source.isPrimary,
          })
        : new MouseEvent(type, mouse);

    FORWARDED_INPUT_EVENTS.add(event);
    document.dispatchEvent(event);
  }

  setCursor(cursor: string) {
    // Never load a child page's cursor URL in the trusted host.
    if (
      this.previewLayer &&
      this.presentation === "preview" &&
      /^[a-z-]+$/.test(cursor)
    )
      this.previewLayer.style.cursor = cursor;
  }

  private handlePointerMove = (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || FORWARDED_INPUT_EVENTS.has(event))
      return;
    if (this.isForwardingPoint(event)) {
      if (!this.consumeForwardedEvent(event)) return;
      this.forwardedPointerInside = true;
      this.queueForwardedMouseMove(event);
      return;
    }

    if (this._isObscured && this.forwardedPointerInside && !this.closing) {
      this.forwardedPointerInside = false;
      this.flushForwardedMouseMove();
      this.forwardMouseEvent(event, "leave");
    }
  };

  private handlePointerDown = (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || FORWARDED_INPUT_EVENTS.has(event))
      return;
    if (!this.isForwardingPoint(event)) {
      this.forwardedFocus = false;
      this.forwardedComposing = false;
      return;
    }
    if (!this.consumeForwardedEvent(event)) return;
    this.forwardedPointerId = event.pointerId;
    this.forwardedPointerInside = true;
    this.forwardedFocus = true;
    this.forwardedComposing = false;
    this.forwardMouseEvent(event, "down");
    this.dispatchHostEvent("pointerdown", event);
  };

  private handlePointerUp = (event: PointerEvent) => {
    if (
      event.pointerType !== "mouse" ||
      this.forwardedPointerId !== event.pointerId ||
      FORWARDED_INPUT_EVENTS.has(event)
    )
      return;
    const onPreview = this.isForwardingPoint(event);
    if (onPreview) this.consumeForwardedEvent(event);
    else FORWARDED_INPUT_EVENTS.add(event);
    this.flushForwardedMouseMove();
    this.forwardMouseEvent(event, "up");
    this.forwardedPointerId = null;
    if (onPreview)
      this.dispatchHostEvent("click", event, this.forwardedClickCount);
  };

  private handlePointerCancel = (event: PointerEvent) => {
    if (
      event.pointerType !== "mouse" ||
      this.forwardedPointerId !== event.pointerId ||
      FORWARDED_INPUT_EVENTS.has(event)
    )
      return;
    if (this.isForwardingPoint(event)) this.consumeForwardedEvent(event);
    else FORWARDED_INPUT_EVENTS.add(event);
    this.flushForwardedMouseMove();
    this.forwardMouseEvent(event, "cancel");
    this.forwardedPointerId = null;
  };

  private handlePointerLeave = (event: PointerEvent) => {
    if (
      event.pointerType !== "mouse" ||
      !this.forwardedPointerInside ||
      this.closing
    )
      return;
    this.forwardedPointerInside = false;
    this.flushForwardedMouseMove();
    this.forwardMouseEvent(event, "leave");
  };

  private handleWheel = (event: WheelEvent) => {
    if (!this.isForwardingPoint(event) || !this.consumeForwardedEvent(event))
      return;
    this.forwardMouseEvent(event, "wheel");
  };

  private handleClick = (event: MouseEvent) => {
    if (FORWARDED_INPUT_EVENTS.has(event)) return;
    if (event.detail > 0 && this.isForwardingPoint(event))
      this.consumeForwardedEvent(event);
  };

  private handleContextMenu = (event: MouseEvent) => {
    if (this.isForwardingPoint(event)) this.consumeForwardedEvent(event);
  };

  private canForwardKeyboard(event: Event) {
    return (
      this.forwardedFocus &&
      this._isObscured &&
      !this.closing &&
      this.consumeForwardedEvent(event)
    );
  }

  private handleKeyDown = (event: KeyboardEvent) => {
    if (!this.canForwardKeyboard(event)) return;
    const isText =
      !this.forwardedComposing &&
      event.key.length === 1 &&
      !event.ctrlKey &&
      !event.altKey &&
      !event.metaKey;
    this.sendForwardedKeyboardEvent({
      type: "keyDown",
      key: event.key,
      code: event.code,
      keyCode: event.keyCode,
      location: event.location,
      repeat: event.repeat,
      ...(isText ? { text: event.key } : {}),
      ctrlKey: event.ctrlKey,
      shiftKey: event.shiftKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
    });
  };

  private handleKeyUp = (event: KeyboardEvent) => {
    if (!this.canForwardKeyboard(event)) return;
    this.sendForwardedKeyboardEvent({
      type: "keyUp",
      key: event.key,
      code: event.code,
      keyCode: event.keyCode,
      location: event.location,
      ctrlKey: event.ctrlKey,
      shiftKey: event.shiftKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
    });
  };

  private handleCompositionStart = (event: CompositionEvent) => {
    if (!this.canForwardKeyboard(event)) return;
    this.forwardedComposing = true;
  };

  private handleCompositionUpdate = (event: CompositionEvent) => {
    if (!this.canForwardKeyboard(event)) return;
    this.sendForwardedKeyboardEvent({
      type: "imeSetComposition",
      text: event.data,
    });
  };

  private handleCompositionEnd = (event: CompositionEvent) => {
    if (!this.canForwardKeyboard(event)) return;
    this.forwardedComposing = false;
    this.sendForwardedKeyboardEvent({ type: "imeSetComposition", text: "" });
    if (event.data)
      this.sendForwardedKeyboardEvent({ type: "insertText", text: event.data });
  };

  private handlePaste = (event: ClipboardEvent) => {
    if (!this.forwardedFocus || !this._isObscured || this.closing) return;
    const text = event.clipboardData?.getData("text/plain");
    if (!text || !this.consumeForwardedEvent(event)) return;
    this.sendForwardedKeyboardEvent({ type: "insertText", text });
  };

  private mouseEventPayload(
    event: MouseEvent | WheelEvent,
    type: ForwardedMouseEvent["type"],
  ): ForwardedMouseEvent {
    const rect = this.container!.getBoundingClientRect();

    const x = event.clientX - rect.left;
    const y = event.clientY - rect.top;
    let detail = event.detail;
    if (type === "down") {
      const now = performance.now();
      this.forwardedClickCount =
        now - this.lastForwardedClickAt < 500 &&
        Math.abs(x - this.lastForwardedClickX) <= 4 &&
        Math.abs(y - this.lastForwardedClickY) <= 4
          ? this.forwardedClickCount + 1
          : 1;
      this.lastForwardedClickAt = now;
      this.lastForwardedClickX = x;
      this.lastForwardedClickY = y;
      detail = this.forwardedClickCount;
    } else if (type === "up") {
      detail = this.forwardedClickCount;
    }
    return {
      type,
      x,
      y,
      button: event.button,
      buttons: event instanceof MouseEvent ? event.buttons : 0,
      detail,
      ctrlKey: event.ctrlKey,
      shiftKey: event.shiftKey,
      altKey: event.altKey,
      metaKey: event.metaKey,
      ...(event instanceof WheelEvent
        ? { deltaX: event.deltaX, deltaY: event.deltaY }
        : {}),
    };
  }

  private queueForwardedMouseMove(event: PointerEvent) {
    this.pendingPointerMove = this.mouseEventPayload(event, "move");
    if (this.pointerMoveFrame !== null) return;
    this.pointerMoveFrame = requestAnimationFrame(() => {
      this.pointerMoveFrame = null;
      this.flushForwardedMouseMove();
    });
  }

  private flushForwardedMouseMove() {
    if (this.pointerMoveFrame !== null)
      cancelAnimationFrame(this.pointerMoveFrame);
    this.pointerMoveFrame = null;
    const event = this.pendingPointerMove;
    this.pendingPointerMove = null;
    if (event) this.sendForwardedMouseEvent(event);
  }

  private forwardMouseEvent(
    event: MouseEvent | WheelEvent,
    type: ForwardedMouseEvent["type"],
  ) {
    this.sendForwardedMouseEvent(this.mouseEventPayload(event, type));
  }

  private sendForwardedMouseEvent(event: ForwardedMouseEvent) {
    if (this.closing) return;
    if (event.type === "wheel" || (event.type === "move" && event.buttons)) {
      this.boostPreview(FORWARDING_ACTIVITY_MS);
    } else {
      // Hover and clicks can update a control without moving the page.
      this.nextPreviewAt = Math.min(
        this.nextPreviewAt,
        performance.now() + PREVIEW_REFRESH_IDLE_MS,
      );
    }
    const input: ForwardedInput = { kind: "mouse", event };
    if (event.type === "move") {
      this.pendingForwardedMove = input;
    } else {
      if (
        ["up", "cancel", "leave"].includes(event.type) &&
        this.pendingForwardedMove
      ) {
        this.forwardedInputQueue.push(this.pendingForwardedMove);
      }
      this.pendingForwardedMove = null;
      this.forwardedInputQueue.push(input);
    }
    this.pumpForwardedInput();
  }

  private sendForwardedKeyboardEvent(event: ForwardedKeyboardEvent) {
    if (this.closing) return;
    this.boostPreview(FORWARDING_ACTIVITY_MS);
    this.pendingForwardedMove = null;
    this.forwardedInputQueue.push({
      kind: "keyboard",
      event,
    });
    this.pumpForwardedInput();
  }

  private pumpForwardedInput() {
    if (this.forwardingInputBusy) return;
    const input = this.forwardedInputQueue.shift() ?? this.pendingForwardedMove;
    if (!input) return;
    if (input === this.pendingForwardedMove) this.pendingForwardedMove = null;
    if (this.closing) {
      this.pumpForwardedInput();
      return;
    }

    const id = this.id;
    const command =
      input.kind === "mouse" ? "forward_mouse" : "forward_keyboard";
    this.forwardingInputBusy = true;
    void this.invoke(command, { id, event: input.event })
      .catch((error) => {
        if (!this.closing) this.report(error);
      })
      .finally(() => {
        this.forwardingInputBusy = false;
        this.pumpForwardedInput();
      });
  }

  private positionPreview(
    frame: HTMLCanvasElement | HTMLVideoElement,
    container: HTMLElement,
    rect: DOMRect,
  ) {
    const bounds = webviewBounds(rect);
    const style = getComputedStyle(container);
    frame.style.clipPath = previewClip(container, rect, bounds);
    frame.style.left = `${bounds.x - rect.x - parseFloat(style.borderLeftWidth)}px`;
    frame.style.top = `${bounds.y - rect.y - parseFloat(style.borderTopWidth)}px`;
    frame.style.width = `${bounds.width}px`;
    frame.style.height = `${bounds.height}px`;
  }

  private async refreshDetail(motion: PreviewMotion, cutoff: number) {
    const revision = this.mountRevision;
    let bitmap: ImageBitmap | undefined;
    try {
      const bytes = await this.invoke<ArrayBuffer>("capture_frame", {
        id: this.id,
        mode: "detail",
      });
      if (motion !== this.motionLayer) return;
      bitmap = await createImageBitmap(new Blob([bytes]));
      if (motion !== this.motionLayer || revision !== this.mountRevision)
        return;
      motion.finishDetail(bitmap, cutoff);
    } catch {
      // Keep the stream visible and back off before retrying a failed snapshot.
      motion.finishDetail(undefined, cutoff);
    } finally {
      bitmap?.close();
    }
  }

  private slowPreview(now: number) {
    if (now < this.previewActiveUntil) return;
    this.previewInterval = Math.min(
      this.previewInterval * 2,
      PREVIEW_REFRESH_STATIC_MS,
    );
    this.nextPreviewAt = now + this.previewInterval;
  }

  private retryStream(mode: "full" | "motion") {
    const now = performance.now();
    if (mode === "full") this.quality.backOff(now);
    else this.motionRetryAt = now + MOTION_RETRY_MS;
    this.nextPreviewAt = 0;
  }

  private async refreshPreview(container: HTMLElement) {
    const layer = this.previewLayer;
    const now = performance.now();
    const active = now < this.previewActiveUntil;
    if (!layer || this.pendingPreviews >= (active ? PREVIEW_MAX_PENDING : 1))
      return;
    // Keep the stream open to detect new motion without polling full-size screenshots.
    const streaming = now >= this.motionRetryAt;
    const mode = streaming ? (this.quality.full ? "full" : "motion") : "still";
    if (mode !== this.previewMode) {
      // Drain the old stream and keep its last picture until the new one arrives.
      if (this.pendingPreviews) return;
      this.displayedFrame = this.requestedFrame;
      this.previewBytes = null;
      this.previewMode = mode;
      this.motionDeadline = now + MOTION_TIMEOUT_MS;
    }
    const revision = this.mountRevision;
    const sequence = ++this.requestedFrame;
    const stale = () =>
      sequence <= this.displayedFrame ||
      this.previewLayer !== layer ||
      revision !== this.mountRevision ||
      !this._isObscured;
    this.pendingPreviews++;
    // rAF already paces active streams. A 10 ms floor skips every other
    // refresh at 165 Hz. Keep it for idle probes and fallback screenshots.
    this.nextPreviewAt = active && streaming ? 0 : now + PREVIEW_MIN_INTERVAL_MS;
    let bitmap: ImageBitmap | VideoFrame | undefined;
    try {
      const bytes = await this.invoke<ArrayBuffer>("capture_frame", {
        id: this.id,
        mode,
        nativeBase64: streaming && !!fromBase64,
      });
      if (stale()) return;
      // Stream responses always contain CPU load, even when the page is idle.
      const header = streaming ? new DataView(bytes) : null;
      if (header) this.quality.sample(header.getUint8(0), performance.now());
      if (mode !== "still" && bytes.byteLength === 1) {
        if (this.motionDeadline && performance.now() >= this.motionDeadline) {
          this.retryStream(mode);
        } else if (
          !this.motionDeadline &&
          this.quality.full === (mode === "full")
        ) {
          this.slowPreview(now);
        }
        return;
      }
      this.motionDeadline = 0;
      const capturedAt = header
        ? header.getFloat64(1, true) - performance.timeOrigin
        : 0;
      const payload = new Uint8Array(bytes, streaming ? 9 : 0);
      const frame = streaming && fromBase64 && payload[0] === 0x2f
        ? fromBase64(base64Text.decode(payload))
        : payload;
      if (samePreview(this.previewBytes, frame)) {
        this.displayedFrame = sequence;
        this.slowPreview(now);
        return;
      }
      if (!this.preview) {
        const canvas = document.createElement("canvas");
        canvas.style.cssText =
          "position:absolute;max-width:none;max-height:none;pointer-events:none;cursor:inherit";
        this.positionPreview(
          canvas,
          container,
          container.getBoundingClientRect(),
        );
        layer.append(canvas);
        this.preview = canvas;
      }
      if (streaming) {
        this.motionLayer ??= new PreviewMotion(this.preview);
        const rect = this.lastRect;
        const tiled = mode === "motion" && rect;
        const decoded = await this.motionLayer.decode(
          frame,
          tiled ? Math.round(rect.width * this.lastPixelRatio) : 0,
          tiled ? Math.round(rect.height * this.lastPixelRatio) : 0,
        );
        bitmap = decoded.image;
        if (
          stale() ||
          !layer.isConnected ||
          !layer.clientWidth ||
          !layer.clientHeight
        )
          return;
        if (this.motionLayer.draw(decoded, capturedAt))
          this.boostPreview(PREVIEW_MOTION_MS);
        else this.slowPreview(now);
        if (mode === "full")
          this.quality.painted(capturedAt, performance.now());
      } else {
        bitmap = await createImageBitmap(new Blob([frame]));
        if (
          stale() ||
          !layer.isConnected ||
          !layer.clientWidth ||
          !layer.clientHeight
        )
          return;
        this.motionLayer?.dispose();
        this.motionLayer = null;
        const canvas = this.preview;
        if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
        if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
        canvas.getContext("2d")!.drawImage(bitmap, 0, 0);
        this.boostPreview(PREVIEW_MOTION_MS);
      }
      this.previewBytes = frame;
      this.displayedFrame = sequence;
    } catch (error) {
      if (!stale()) {
        if (mode === "still") this.report(error);
        if (mode === "still") this.nextPreviewAt = performance.now() + 200;
        else this.retryStream(mode);
      }
    } finally {
      bitmap?.close();
      this.pendingPreviews--;
      // A poll may be waiting for the next frame throughout an animation.
      // Allow settled tiles to refresh, but don't count that wait as idle.
      const current = this.motionLayer;
      const rect = this.lastRect;
      if (
        current &&
        rect &&
        this.previewMode === "motion" &&
        !this.quality.full &&
        this.previewLayer === layer &&
        this._isObscured &&
        this.previewInView
      ) {
        const cutoff = current.detailCutoff(
          performance.now(),
          Math.round(rect.width * this.lastPixelRatio),
          Math.round(rect.height * this.lastPixelRatio),
          this.pendingPreviews > 0,
        );
        if (cutoff) void this.refreshDetail(current, cutoff);
      }
    }
  }

  private pending?: Promise<void>;
  private updateBounds() {
    if (this.pending && this.texture && this.container)
      this.positionPreview(this.texture.video, this.container, this.container.getBoundingClientRect());
    void this.sync().catch((e) => {
      if (!this.closing) this.report(e);
    });
  }

  private sync(): Promise<void> {
    if (this.pending) {
      this._needsUpdateBounds = true;
      return this.pending;
    }
    this._isUpdatingBounds = true;
    this.pending = this.drain().finally(() => {
      this._isUpdatingBounds = false;
      this.pending = undefined;
      if (this._needsUpdateBounds && !this.closing) this.updateBounds();
    });
    return this.pending;
  }

  private async drain() {
    do {
      this._needsUpdateBounds = false;
      const container = this.container;
      if (!container || this.closing) return;
      if (!this.known && !this.forced) return;
      const layout = layoutFor(
        container,
        this.known && !this.previewInView
          ? "hidden"
          : this._isObscured
            ? "preview"
            : "native",
      );
      if (this.previewLayer)
        this.previewLayer.style.pointerEvents =
          layout.presentation === "preview" ? "auto" : "none";
      if (this.preview)
        this.positionPreview(
          this.preview,
          container,
          container.getBoundingClientRect(),
        );
      const preview = layout.presentation === "preview";
      const native = layout.presentation === "native";
      const size = [layout.width, layout.height, window.devicePixelRatio].join("/");
      const wantsTexture = (preview || (native && !this.nativeCaptureFailed)) && this.backend !== "jpeg" &&
        !this.textureFailed && textureAvailable();
      if (wantsTexture && this.texture) {
        const current = this.texture;
        this.positionPreview(current.video, container, container.getBoundingClientRect());
        const switching = this.presentation !== layout.presentation;
        if (!switching && preview && !current.shouldResize(size, () => this.updateBounds())) continue;
        try {
          await this.invoke("apply_presentation", {
            id: this.id, layout: { ...layout, texture: true }, reuseTexture: true,
          });
          if (this.closing) return;
          current.resized(size);
          if (switching) {
            this.presentation = layout.presentation;
            this.setForwardingListeners(preview);
            if (native) {
              this.nativeCaptureFailed = false;
              this.clearPreview();
            } else this.activeBackend = "texture";
          }
          continue;
        } catch (error) {
          if (this.closing || this.texture !== current) return;
          if (!(error instanceof WebviewError) || error.code !== "TEXTURE_UNAVAILABLE") throw error;
        }
      }
      this.texture?.dispose();
      this.texture = undefined;
      this.activeBackend = null;
      const apply = (texture: boolean) =>
        this.invoke<string | null>("apply_presentation", { id: this.id, layout: { ...layout, texture } });
      const unavailable = async (error?: unknown): Promise<never> => {
        await this.invoke("apply_presentation", {
          id: this.id, layout: layoutFor(container, "hidden"),
        });
        this.presentation = "hidden";
        this.setForwardingListeners(false);
        if (this.previewLayer) this.previewLayer.style.pointerEvents = "none";
        throw new WebviewError("TEXTURE_UNAVAILABLE", error ? String(error) : undefined);
      };
      if (wantsTexture) {
        try {
          const id = await apply(true);
          if (this.closing) return;
          if (!id || !this.previewLayer) throw new WebviewError("TEXTURE_UNAVAILABLE");
          if (!this.video) {
            this.video = document.createElement("video");
            // Keep any fallback canvas on top until the first texture frame arrives.
            this.previewLayer.prepend(this.video);
          }
          const texture = this.texture = new TexturePreview(size, this.video);
          this.positionPreview(texture.video, container, container.getBoundingClientRect());
          const lost = () => {
            if (this.closing || this.texture !== texture) return;
            if (this.presentation === "native") this.nativeCaptureFailed = true;
            else this.textureFailed = true;
            this.updateBounds();
          };
          const connected = texture.connect(id, lost);
          // A minimized native window can have no frames. Never block an occlusion on it.
          if (preview) await connected;
          else void connected.catch(lost);
          if (this.closing) return;
          this.preview?.remove();
          this.preview = null;
          this.activeBackend = preview ? "texture" : null;
        } catch (error) {
          if (this.closing) return;
          this.texture?.dispose();
          this.texture = undefined;
          if (error instanceof WebviewError && error.code !== "TEXTURE_UNAVAILABLE") throw error;
          if (native) this.nativeCaptureFailed = true;
          else this.textureFailed = true;
          if (preview && this.backend === "texture") return unavailable(error);
          await apply(false);
          if (preview) this.activeBackend = "jpeg";
        }
      } else {
        if (preview && this.backend === "texture") return unavailable();
        await apply(false);
        if (preview) this.activeBackend = "jpeg";
      }
      if (this.closing) return;
      if (this.presentation !== layout.presentation) {
        this.presentation = layout.presentation;
        this.setForwardingListeners(this.presentation === "preview");
        if (this.presentation === "hidden") this.nativeCaptureFailed = false;
        if (this.presentation !== "preview") this.clearPreview();
        else this.nextPreviewAt = 0;
      }
    } while (this._needsUpdateBounds);
  }

  dispose() {
    this.closing = this._isDestroyed = true;
    document.removeEventListener("visibilitychange", this.visibility);
    this.resizeObserver?.disconnect();
    this.stopAutoUpdate();
    this.video = undefined;
    this.restoreIsolation?.();
    if (this.container) this.restoreContainerPosition(this.container);
    this.container = null;
    this.setForwardingListeners(false);
  }
}
