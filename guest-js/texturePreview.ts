import { WebviewError } from "./bridge.js";

const RESIZE_INTERVAL_MS = 1000 / 60;

type TextureHost = {
  getTextureStream?: (id: string) => Promise<MediaStream>;
};

function host() {
  return (window as Window & { chrome?: { webview?: TextureHost } }).chrome?.webview;
}

export function textureAvailable() {
  return typeof host()?.getTextureStream === "function";
}

export class TexturePreview {
  private stream?: MediaStream;
  private closed = false;
  private cancel?: () => void;
  private nextResizeAt = 0;
  private resizeTimer?: ReturnType<typeof setTimeout>;

  constructor(private size: string, readonly video: HTMLVideoElement) {
    this.video.muted = true;
    this.video.playsInline = true;
    this.video.autoplay = true;
    this.video.disablePictureInPicture = true;
    this.video.style.cssText =
      "position:absolute;max-width:none;max-height:none;pointer-events:none;object-fit:fill;cursor:inherit";
  }

  // Apply the first change immediately. Later changes share one fixed deadline.
  shouldResize(size: string, recheck: () => void) {
    const now = performance.now();
    if (size !== this.size && now < this.nextResizeAt) {
      if (this.resizeTimer === undefined) {
        this.resizeTimer = setTimeout(() => {
          this.resizeTimer = undefined;
          if (!this.closed) recheck();
        }, Math.ceil(this.nextResizeAt - now));
      }
      return false;
    }
    clearTimeout(this.resizeTimer);
    this.resizeTimer = undefined;
    if (size === this.size) return false;
    this.nextResizeAt = now + RESIZE_INTERVAL_MS;
    return true;
  }

  resized(size: string) {
    this.size = size;
  }

  async connect(id: string, lost: () => void) {
    const receiver = host();
    if (!receiver?.getTextureStream) throw new WebviewError("TEXTURE_UNAVAILABLE");
    const { video } = this;
    await new Promise<void>((resolve, reject) => {
      let playing = false;
      const timer = setTimeout(() => fail("Timed out waiting for a texture frame"), 2500);
      const fail = (message: string) => {
        clearTimeout(timer);
        if (this.closed) return;
        if (playing) lost();
        else reject(new WebviewError("TEXTURE_UNAVAILABLE", message));
      };
      this.cancel = () => {
        clearTimeout(timer);
        video.cancelVideoFrameCallback(firstFrame);
        resolve();
      };
      video.onerror = () => fail("Texture playback failed");
      const firstFrame = video.requestVideoFrameCallback(() => {
        if (this.closed) return;
        clearTimeout(timer);
        playing = true;
        resolve();
      });
      Promise.resolve(receiver.getTextureStream!(id)).then(async stream => {
        if (this.closed) {
          for (const track of stream.getTracks()) track.stop();
          return;
        }
        this.stream = stream;
        const track = stream.getVideoTracks()[0];
        if (!track || track.readyState === "ended") throw Error("Missing texture video track");
        track.onended = () => fail("Texture stream ended");
        video.srcObject = stream;
        await video.play();
      }).catch(e => fail(String(e)));
    });
  }

  dispose() {
    this.closed = true;
    clearTimeout(this.resizeTimer);
    this.cancel?.();
    this.video.onerror = null;
    for (const track of this.stream?.getTracks() ?? []) {
      track.onended = null;
      track.stop();
    }
    this.video.srcObject = null;
  }
}
