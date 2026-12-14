import { test } from "node:test";
import assert from "node:assert/strict";
import { WebviewFabric as fabric, WebviewError } from "../dist/index.js";

const tick = () => new Promise((resolve) => setImmediate(resolve));
const calls = [];
let channel,
  observe,
  revision = 0,
  generation = 0;
const records = new Map();
const document = {
  createElement: () => ({ style: {}, remove() {} }),
  addEventListener() {},
  removeEventListener() {},
};
const target = () => ({
  ownerDocument: document,
  isConnected: true,
  prepend() {},
  getBoundingClientRect: () => ({ x: 11.3, y: 8, width: 400, height: 300 }),
});
Object.assign(globalThis, {
  document,
  window: {
    devicePixelRatio: 2,
    addEventListener() {},
    removeEventListener() {},
    __TAURI_INTERNALS__: {
      transformCallback: () => 1,
      invoke: async (command, args) => {
        const cmd = command.split("|")[1];
        calls.push({ cmd, ...args });
        const p = records.get(args.id);
        switch (cmd) {
          case "subscribe":
            channel = args.channel;
            break;
          case "create_page": {
            const o = args.options;
            if (!records.has(o.id))
              records.set(o.id, {
                ...o,
                generation: ++generation,
                revision: ++revision,
                state: "logical",
                active: null,
              });
            return records.get(o.id);
          }
          case "mount_page": {
            const page = {
              ...p,
              active: args.token,
              state: "mounted",
              revision: ++revision,
            };
            records.set(p.id, page);
            channel.onmessage({
              page,
              pageId: p.id,
              type: p.active ? "moved" : "mounted",
              replaced: args.replace,
            });
            return page;
          }
          case "get_page":
            if (!p) throw { code: "PAGE_NOT_FOUND" };
            return p;
          case "close_page": {
            const page = {
              ...p,
              state: "closed",
              active: null,
              revision: ++revision,
            };
            channel.onmessage({ page, pageId: p.id, type: "closed" });
            records.delete(args.id);
            break;
          }
        }
      },
    },
  },
  IntersectionObserverEntry: class {},
  IntersectionObserver: class {
    constructor(cb) {
      observe = cb;
    }
    observe() {}
    disconnect() {}
  },
  MutationObserver: class {
    observe() {}
    disconnect() {}
  },
  ResizeObserver: class {
    observe() {}
    disconnect() {}
  },
  requestAnimationFrame: () => 1,
  cancelAnimationFrame() {},
  getComputedStyle: () => ({
    position: "relative",
    borderTopLeftRadius: "10%",
    borderTopRightRadius: "0px",
    borderBottomLeftRadius: "0px",
    borderBottomRightRadius: "0px",
  }),
});

test("one handle per generation and idempotent close", async () => {
  const options = { id: "one", url: "/local" };
  const [p, q] = await Promise.all([
    fabric.getOrCreate(options),
    fabric.getOrCreate(options),
  ]);
  assert.equal(p, q);
  assert.equal(await fabric.get("one"), p);
  await Promise.all([p.close(), q.close()]);
  assert.equal(await fabric.has("one"), false);
  const replacement = await fabric.create(options);
  assert.notEqual(replacement, p);
  await assert.rejects(p.mount(target()), { code: "PAGE_CLOSED" });
  await Promise.all([replacement.close(), replacement.close()]);
  assert.equal(calls.filter((c) => c.cmd === "close_page").length, 2);
});

test("automatic preview, clip, visibility, takeover and stale callbacks", async () => {
  const page = await fabric.create({ id: "editor", url: "/editor" });
  const element = target();
  const mount = await page.mount(element);
  await assert.rejects(page.mount(element), { code: "CONTAINER_OCCUPIED" });
  const layout = () =>
    calls.findLast((c) => c.cmd === "apply_presentation").layout;
  const intersect = async (ratio) => {
    observe([{ intersectionRatio: ratio, isIntersecting: ratio > 0 }]);
    await tick();
  };
  await intersect(1);
  assert.equal(layout().presentation, "native");
  assert.equal(layout().x, 11.5);
  assert.deepEqual(layout().cornerRadii[0], [40, 30]);
  await intersect(0.5);
  assert.equal(layout().presentation, "preview");
  await mount.setDisplayMode("preview");
  await intersect(1);
  assert.equal(layout().presentation, "preview");
  await mount.setDisplayMode("auto");
  assert.equal(layout().presentation, "native");
  await intersect(0);
  assert.equal(layout().presentation, "hidden");
  const stale = observe;
  const current = await page.mount(target());
  await mount.unmount();
  await intersect(1);
  stale([{ intersectionRatio: 0, isIntersecting: false }]);
  await tick();
  assert.equal(current.active, true);
  assert.equal(layout().presentation, "native");
  assert.equal(mount.active, false);
  await assert.rejects(mount.setDisplayMode("auto"), WebviewError);
  const last = await current.moveTo(element);
  await current.unmount();
  assert.equal(last.active, true);
  await page.close();
  assert.equal(last.active, false);
});

test("ordered hooks, rejected before and isolated after exceptions", async () => {
  const page = await fabric.create({ id: "hooks", url: "/" });
  const order = [];
  const off = await fabric.on("beforeClose", async () => {
    await tick();
    order.push(1);
  });
  await page.on("beforeClose", () => {
    order.push(2);
    throw Error("veto");
  });
  let errors = 0;
  await page.on("error", () => errors++);
  channel.onmessage({
    request: 7,
    type: "beforeClose",
    page: page.info,
    pageId: page.id,
  });
  await tick();
  await tick();
  assert.deepEqual(order, [1, 2]);
  assert.equal(calls.findLast((c) => c.cmd === "resolve_hook").result, false);
  await off();
  await page.on("mounted", () => {
    throw Error("after");
  });
  const m = await page.mount(target());
  assert.equal(m.active, true);
  assert.equal(errors, 2);
  channel.onmessage({
    type: "unmounted",
    page: { ...page.info, revision: 0, active: null },
  });
  assert.equal(m.active, true);
  await page.close();
});
