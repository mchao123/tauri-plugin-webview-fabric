const TILE = 32;
const SETTLE_MS = 14;
const LARGE_SETTLE_MS = 26;
const PARTIAL_SETTLE_MS = 65;
const DETAIL_INTERVAL_MS = 160;

// CPU is shared across windows, but each view has its own capture and decode cost.
export class PreviewQuality {
  full = false;
  private lowSince?: number;
  private retryAt = 0;
  private slowFrames = 0;
  private lastFrame = 0;

  sample(cpu: number, now: number) {
    // 255 means the system does not yet have a valid CPU sample.
    if (cpu >= 75) {
      if (this.full) this.backOff(now, 3000);
      this.lowSince = undefined;
    } else if (cpu <= 45) {
      this.lowSince ??= now;
      if (now >= this.retryAt && now - this.lowSince >= 500) this.full = true;
    } else {
      this.lowSince = undefined;
    }
  }

  painted(capturedAt: number, now: number) {
    // A single busy core can limit a large stream even at low system load.
    // Measure frame age, not the interval between changes on a static page.
    if (now - this.lastFrame > 500) this.slowFrames = 0;
    this.lastFrame = now;
    this.slowFrames = capturedAt > 0 && now - capturedAt > 30 ? this.slowFrames + 1 : 0;
    if (this.slowFrames >= 5) this.backOff(now);
  }

  backOff(now: number, duration = 15000) {
    this.full = false;
    this.slowFrames = 0;
    this.retryAt = now + duration;
  }
}

type DecodedFrame = {
  image: VideoFrame | ImageBitmap;
  width: number;
  height: number;
  pixels: Uint32Array;
  planar: boolean;
};

type DirectFrame = Pick<DecodedFrame, "image" | "width" | "height">;

function coversTarget(width: number, height: number, targetWidth: number, targetHeight: number) {
  return width >= targetWidth - 1 && height >= targetHeight - 1;
}

// Compare consecutive stream frames at their encoded size. A separate native-size
// background shows through wherever the motion canvas has been cleared.
export class PreviewMotion {
  private columns = 0;
  private rows = 0;
  private buffer?: CanvasRenderingContext2D;
  private readonly context: CanvasRenderingContext2D;
  private previous?: Uint32Array;
  private spare?: Uint32Array;
  private planar = false;
  private useDecoder = typeof ImageDecoder !== "undefined";
  private changedAt = new Float64Array(0);
  private lastChange = 0;
  private lastDraw = 0;
  private lastDetail = 0;
  private detailInterval = DETAIL_INTERVAL_MS;
  private retryAt = 0;
  private detailPending = 0;
  private detail?: HTMLCanvasElement;

  constructor(readonly canvas: HTMLCanvasElement) {
    this.context = canvas.getContext("2d")!;
  }

  dispose() {
    this.detailPending = 0;
    this.detail?.remove();
    this.detail = undefined;
  }

  detailCutoff(now: number, width: number, height: number, pending = false) {
    if (!this.lastChange || this.detailPending || now < this.retryAt) return 0;
    if (coversTarget(this.canvas.width, this.canvas.height, width, height)) return 0;
    // Give a trailing compositor frame one more refresh on large viewports.
    const idle = !pending && now - this.lastDraw >= (width * height > 4_000_000 ? LARGE_SETTLE_MS : SETTLE_MS);
    if (!idle && now - this.lastDetail < this.detailInterval) return 0;
    if (!idle && !this.changedAt.some(t => t > 0 && now - t >= PARTIAL_SETTLE_MS)) return 0;
    this.detailPending = now;
    this.lastDetail = now;
    // Capture can run while a tile is settling. The frame is safe to show
    // for every tile that has not changed since the request was issued.
    return now;
  }

  finishDetail(bitmap: ImageBitmap | undefined, cutoff: number) {
    // A resize or a switch to direct drawing invalidates outstanding snapshots.
    if (this.detailPending !== cutoff) return;
    this.detailPending = 0;
    if (!bitmap) {
      this.retryAt = performance.now() + DETAIL_INTERVAL_MS;
      return;
    }
    // Limit the time spent on expensive background snapshots during motion.
    // The final, idle refresh bypasses this interval.
    this.detailInterval = Math.min(400, Math.max(DETAIL_INTERVAL_MS, (performance.now() - cutoff) * 6));
    const detail = this.detail ??= document.createElement("canvas");
    if (!detail.parentNode) {
      detail.style.cssText = this.canvas.style.cssText;
      detail.style.pointerEvents = "none";
      this.canvas.before(detail);
    }
    if (detail.width !== bitmap.width) detail.width = bitmap.width;
    if (detail.height !== bitmap.height) detail.height = bitmap.height;
    const renderer = detail.getContext("bitmaprenderer");
    if (renderer) {
      renderer.transferFromImageBitmap(bitmap);
    } else {
      detail.getContext("2d")!.drawImage(bitmap, 0, 0);
    }
    // Never reveal a slower screenshot over a tile that moved during capture.
    if (this.lastChange <= cutoff) {
      this.context.clearRect(0, 0, this.canvas.width, this.canvas.height);
      this.changedAt.fill(0);
      this.lastChange = 0;
      return;
    }
    // Clear each settled run with a single canvas command.
    const { columns, rows, changedAt } = this;
    for (let row = 0; row < rows; row++) {
      let start = -1;
      for (let col = 0; col <= columns; col++) {
        const i = row * columns + col;
        if (col < columns && changedAt[i] && changedAt[i] <= cutoff) {
          if (start < 0) start = col;
          changedAt[i] = 0;
        } else if (start >= 0) {
          this.context.clearRect(start * TILE, row * TILE, (col - start) * TILE, TILE);
          start = -1;
        }
      }
    }
  }

  async decode(bytes: Uint8Array<ArrayBuffer>, targetWidth: number, targetHeight: number): Promise<DecodedFrame | DirectFrame> {
    // WebCodecs exposes decoded pixels directly, avoiding a second 4K canvas
    // and synchronous readback. Other engines can use the bitmap path.
    if (this.useDecoder && bytes[0] === 0xff) {
      let decoder: ImageDecoder | undefined;
      let image: VideoFrame | undefined;
      try {
        decoder = new ImageDecoder({ type: "image/jpeg", data: bytes });
        image = (await decoder.decode()).image;
        const { displayWidth: width, displayHeight: height } = image;
        // Tile history only serves the high-resolution background. At native
        // size the decoded frame can go straight to the visible canvas.
        if (coversTarget(width, height, targetWidth, targetHeight)) return { image, width, height };
        // Compare four samples per word. Odd sizes and non-I420 decoders
        // use packed RGBA so we never mistake row padding for image data.
        const planar = image.format === "I420" && width % 8 === 0 && height % 2 === 0;
        const area = width * height;
        const length = planar ? area * 3 / 8 : area;
        const pixels = this.spare?.length === length ? this.spare : new Uint32Array(length);
        this.spare = undefined;
        if (planar) {
          await image.copyTo(pixels, { layout: [
            { offset: 0, stride: width },
            { offset: area, stride: width / 2 },
            { offset: area + area / 4, stride: width / 2 },
          ] });
        } else {
          await image.copyTo(pixels, { format: "RGBA" });
        }
        return { image, pixels, width, height, planar };
      } catch {
        image?.close();
        this.useDecoder = false;
      } finally {
        decoder?.close();
      }
    }
    const image = await createImageBitmap(new Blob([bytes]));
    const { width, height } = image;
    if (coversTarget(width, height, targetWidth, targetHeight)) return { image, width, height };
    try {
      const buffer = this.buffer ??= document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
      if (buffer.canvas.width !== width) buffer.canvas.width = width;
      if (buffer.canvas.height !== height) buffer.canvas.height = height;
      buffer.drawImage(image, 0, 0);
      const pixels = new Uint32Array(buffer.getImageData(0, 0, width, height).data.buffer);
      return { image, pixels, width, height, planar: false };
    } catch (error) {
      image.close();
      throw error;
    }
  }

  draw(frame: DecodedFrame | DirectFrame, capturedAt: number): boolean {
    const { image: bitmap, width, height } = frame;
    const { canvas, context } = this;
    if (!("pixels" in frame)) {
      if (this.previous) {
        this.dispose();
        this.previous = this.spare = undefined;
        this.lastChange = 0;
      }
      if (canvas.width !== width) canvas.width = width;
      if (canvas.height !== height) canvas.height = height;
      context.drawImage(bitmap, 0, 0);
      return true;
    }
    const { pixels, planar } = frame;
    const drawnAt = performance.now();
    const now = capturedAt > 0 && capturedAt <= drawnAt && drawnAt - capturedAt < 1000 ? capturedAt : drawnAt;
    if (!this.previous || canvas.width !== width || canvas.height !== height || planar !== this.planar) {
      this.dispose();
      canvas.width = width;
      canvas.height = height;
      this.columns = Math.ceil(width / TILE);
      this.rows = Math.ceil(height / TILE);
      this.changedAt = new Float64Array(this.columns * this.rows);
      this.changedAt.fill(now);
      this.lastChange = now;
      this.lastDraw = drawnAt;
      this.lastDetail = 0;
      this.previous = undefined;
      this.planar = planar;
    }
    const previous = this.previous;
    if (!previous) {
      context.drawImage(bitmap, 0, 0);
      this.previous = pixels;
      return true;
    }

    const { columns, rows } = this;
    const dirty = this.detail ? new Path2D() : undefined;
    let changed = 0;
    for (let row = 0; row < rows; row++) {
      const y = row * TILE;
      const bottom = Math.min(y + TILE, height);
      let start = -1;
      for (let col = 0; col <= columns; col++) {
        const x = col * TILE;
        const right = Math.min(x + TILE, width);
        if (col < columns && tileChanged(previous, frame, x, y, right, bottom)) {
          if (start === -1) start = col;
          this.changedAt[row * columns + col] = now;
          changed++;
        } else if (start !== -1) {
          // Combine adjacent dirty tiles into a single copy without scaling.
          const left = start * TILE;
          const w = Math.min(x, width) - left;
          dirty?.rect(left, y, w, bottom - y);
          start = -1;
        }
      }
    }
    if (this.useDecoder) this.spare = previous;
    this.previous = pixels;
    if (!changed) return false;
    this.lastChange = now;
    this.lastDraw = drawnAt;
    if (!dirty || changed === rows * columns) {
      context.drawImage(bitmap, 0, 0);
      return true;
    }
    context.save();
    try {
      context.clip(dirty);
      context.drawImage(bitmap, 0, 0);
    } finally {
      context.restore();
    }
    return true;
  }
}

function tileChanged(previous: Uint32Array, frame: DecodedFrame, x: number, y: number, right: number, bottom: number) {
  const { pixels, width, height, planar } = frame;
  if (!planar) return differs(previous, pixels, 0, width, x, y, right, bottom);
  const luma = width * height / 4;
  return differs(previous, pixels, 0, width / 4, x / 4, y, right / 4, bottom) ||
    differs(previous, pixels, luma, width / 8, x / 8, y / 2, right / 8, bottom / 2) ||
    differs(previous, pixels, luma + luma / 4, width / 8, x / 8, y / 2, right / 8, bottom / 2);
}

function differs(a: Uint32Array, b: Uint32Array, offset: number, stride: number,
  x: number, y: number, right: number, bottom: number) {
  for (let pos = offset + y * stride; pos < offset + bottom * stride; pos += stride) {
    for (let i = pos + x; i < pos + right; i++) {
      if (a[i] !== b[i]) return true;
    }
  }
  return false;
}
