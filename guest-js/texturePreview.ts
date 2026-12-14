import { WebviewError } from "./bridge.js";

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
  readonly video = document.createElement("video");
  private stream?: MediaStream;
  private closed = false;
  private cancel?: () => void;

  constructor(readonly size: string) {
    this.video.muted = true;
    this.video.playsInline = true;
    this.video.autoplay = true;
    this.video.disablePictureInPicture = true;
    this.video.style.cssText =
      "position:absolute;max-width:none;max-height:none;pointer-events:none;object-fit:fill;cursor:inherit";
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
        resolve();
      };
      video.onerror = () => fail("Texture playback failed");
      video.requestVideoFrameCallback(() => {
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
    this.cancel?.();
    this.video.onerror = null;
    for (const track of this.stream?.getTracks() ?? []) {
      track.onended = null;
      track.stop();
    }
    this.video.srcObject = null;
    this.video.remove();
  }
}
