import assert from "node:assert/strict";
import { test } from "node:test";
import { Surface } from "../dist/surface.js";
import { PreviewMotion, PreviewQuality } from "../dist/previewMotion.js";

test("active streams can poll every 165 Hz refresh and back off when idle", async (t) => {
  let now = 1000;
  t.mock.method(performance, "now", () => now);
  for (const full of [false, true]) {
    const surface = new Surface("page", "token", assert.fail);
    surface.previewLayer = {};
    surface._isObscured = true;
    surface.quality.full = full;
    surface.previewMode = full ? "full" : "motion";
    surface.boostPreview(160);
    let calls = 0;
    surface.invoke = async () => {
      calls++;
      return Uint8Array.of(50).buffer;
    };
    for (let i = 0; i < 20; i++) {
      if (now >= surface.nextPreviewAt) await surface.refreshPreview({});
      now += 1000 / 165;
    }
    assert.equal(calls, 20);
    now += 200;
    await surface.refreshPreview({});
    assert.ok(surface.nextPreviewAt > now + 1000 / 165);
  }
});

test("native frames bypass readback and scaled frames retain tile comparison", async (t) => {
  let copies = 0;
  let draws = 0;
  const image = {
    displayWidth: 64, displayHeight: 32, format: "I420",
    copyTo(pixels) { copies++; pixels.fill(1); },
  };
  const original = globalThis.ImageDecoder;
  t.after(() => { globalThis.ImageDecoder = original; });
  globalThis.ImageDecoder = class {
    decode() { return { image }; }
    close() {}
  };
  const context = { drawImage() { draws++; } };
  const motion = new PreviewMotion({ getContext: () => context });
  const jpeg = new Uint8Array([0xff, 0xd8]);
  const paint = async (width) => motion.draw(await motion.decode(jpeg, width, 32), 0);
  assert.equal(await paint(64), true);
  assert.equal(copies, 0);
  assert.equal(await paint(128), true);
  assert.equal(await paint(128), false);
  assert.equal(copies, 2);
  assert.equal(await paint(64), true);
  assert.equal(motion.detailCutoff(performance.now() + 500, 128, 32), 0);
  assert.equal(await paint(128), true);
  assert.equal(draws, 4);
  const now = performance.now();
  assert.equal(motion.detailCutoff(now + 30, 128, 32, true), 0);
  assert.equal(motion.detailCutoff(now + 500, 128, 32, true), now + 500);
  await paint(64);
  motion.finishDetail({ width: 128, height: 32 }, now + 500);
  assert.equal(motion.detail, undefined);
});

test("only sustained frame delay triggers adaptive scaling", () => {
  const quality = new PreviewQuality();
  quality.sample(30, 0);
  quality.sample(30, 501);
  for (const now of [600, 650, 700, 750]) quality.painted(now - 40, now);
  assert.equal(quality.full, true);
  quality.painted(780, 800);
  for (const now of [850, 900, 950, 1000]) quality.painted(now - 40, now);
  assert.equal(quality.full, true);
  quality.painted(1010, 1050);
  assert.equal(quality.full, false);
  quality.sample(20, 1100);
  assert.equal(quality.full, false);
  quality.sample(20, 16500);
  assert.equal(quality.full, true);
});

test("detail clears adjacent tiles together without covering new motion", () => {
  const cleared = [];
  const context = { clearRect(...rect) { cleared.push(rect); } };
  const motion = new PreviewMotion({ getContext: () => context });
  motion.columns = 4;
  motion.rows = 2;
  motion.changedAt = new Float64Array([1, 1, 9, 1, 1, 0, 9, 9]);
  motion.lastChange = 9;
  motion.detailPending = 5;
  motion.detail = { parentNode: {}, getContext: () => ({ transferFromImageBitmap() {} }) };
  motion.finishDetail({ width: 256, height: 128 }, 5);
  assert.deepEqual(cleared, [[0, 0, 64, 32], [96, 0, 32, 32], [0, 32, 32, 32]]);
  assert.deepEqual([...motion.changedAt], [0, 0, 9, 0, 0, 0, 9, 9]);
});

test("slow detail capture backs off during animation but refreshes on idle", (t) => {
  t.mock.method(performance, "now", () => 1100);
  const motion = new PreviewMotion({ width: 64, height: 32, getContext: () => ({}) });
  motion.lastDraw = motion.lastChange = 1050;
  motion.lastDetail = motion.detailPending = 1000;
  motion.changedAt = new Float64Array([1050]);
  motion.detail = { parentNode: {}, getContext: () => ({ transferFromImageBitmap() {} }) };
  motion.finishDetail({ width: 128, height: 64 }, 1000);
  assert.equal(motion.detailCutoff(1200, 128, 64, true), 0);
  assert.equal(motion.detailCutoff(1200, 128, 64, false), 1200);
});

test("bitmap fallback avoids a readback canvas at native size", async (t) => {
  const original = globalThis.createImageBitmap;
  t.after(() => { globalThis.createImageBitmap = original; });
  const image = { width: 640, height: 480 };
  globalThis.createImageBitmap = async () => image;
  const motion = new PreviewMotion({ getContext: () => ({}) });
  const decoded = await motion.decode(new Uint8Array([0]), 640, 480);
  assert.equal(decoded.image, image);
  assert.ok(!("pixels" in decoded));
});
