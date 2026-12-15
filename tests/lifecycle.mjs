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
  append() {},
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
          case "get_history":
            return {
              currentIndex: 1, nativeGeneration: 77,
              entries: [{ id: 101, url: "/" }, { id: 202, url: "/" }],
            };
          case "clear_history":
            return p;
          case "list_pages":
            return [...records.values()];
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

test("independent handles per generation and idempotent close", async () => {
  const options = { id: "one", url: "/local" };
  const [p, q] = await Promise.all([
    fabric.getOrCreate(options),
    fabric.getOrCreate(options),
  ]);
  assert.notEqual(p, q);
  assert.equal(p.info, q.info);
  assert.notEqual(await fabric.get("one"), p);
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

test("dispose isolates listeners, hooks, moved mounts and leases", async () => {
  const a = await fabric.create({ id: "owned", url: "/" });
  const b = (await fabric.list()).find((page) => page.id === a.id);
  assert.notEqual(a, b);
  const first = await a.mount(target());
  const moved = await first.moveTo(target());
  const release = await a.acquire();
  const hold = await b.acquire();
  const callback = () => {
    count++;
  };
  let count = 0;
  await a.on("title", callback);
  await b.on("title", callback);
  await a.on("beforeClose", () => new Promise(() => {}));
  channel.onmessage({ type: "beforeClose", page: a.info, request: 99 });
  const cleanup = a.dispose();
  assert.equal(a.disposed, true);
  assert.equal(a.dispose(), cleanup);
  channel.onmessage({ type: "title", page: b.info });
  await Promise.all([cleanup, release(), release()]);
  await tick();
  assert.equal(count, 1);
  assert.equal(moved.active, false);
  assert.equal(calls.find((c) => c.request === 99).result, true);
  const leases = () =>
    calls.filter((c) => c.cmd === "release_page" && c.id === a.id);
  assert.equal(leases().length, 1);
  await assert.rejects(a.close(), { code: "HANDLE_DISPOSED" });
  await assert.rejects(a.acquire(), { code: "HANDLE_DISPOSED" });
  await Promise.all([b.dispose(), hold()]);
  assert.equal(leases().length, 2);
  await fabric.close(a.id);
});

test("late acquisition and mount are released before dispose resolves", async () => {
  const page = await fabric.create({ id: "late", url: "/" });
  const pending = [
    page.acquire(),
    page.mount(target()),
    page.on("beforeClose", () => false),
  ];
  const cleanup = page.dispose();
  await Promise.all(
    pending.map((p) => assert.rejects(p, { code: "HANDLE_DISPOSED" })),
  );
  await cleanup;
  for (const cmd of ["release_page", "unmount_page"])
    assert.equal(
      calls.filter((c) => c.cmd === cmd && c.id === page.id).length,
      1,
    );
  assert.deepEqual(calls.findLast((c) => c.cmd === "set_hooks").hooks, []);
  await fabric.close(page.id);
});

test("invalid input and pre-aborted waits never wake a page", async () => {
  for (const keepAlive of [-1, 0.5, NaN, Infinity])
    await assert.rejects(fabric.create({ id: "bad", url: "/", keepAlive }), {
      code: "INVALID_OPTIONS",
    });
  const page = await fabric.create({ id: "cold", url: "/" });
  const signal = AbortSignal.abort();
  const cycle = [];
  cycle.push(cycle);
  const start = calls.length;
  await assert.rejects(page.acquire({ signal }), { code: "ABORTED" });
  await assert.rejects(
    page.evaluate(() => null, [cycle]),
    { code: "SERIALIZATION_FAILED", phase: "before-dispatch" },
  );
  await assert.rejects(page.navigate("/next", { waitUntil: "load", signal }), {
    code: "ABORTED",
  });
  await assert.rejects(page.waitForLoadState("load"), {
    code: "NATIVE_UNAVAILABLE",
  });
  assert.equal(calls.length, start);
  await page.close();
});
test("preview backend validation, defaults and moves", async () => {
  const page = await fabric.create({ id: "backend", url: "/" });
  const element = target();
  await assert.rejects(page.mount(element, { previewBackend: "bad" }), {
    code: "INVALID_PREVIEW_BACKEND",
  });
  await assert.rejects(page.mount(element, {
    displayMode: "preview", previewBackend: "texture",
  }), { code: "TEXTURE_UNAVAILABLE" });
  const automatic = await page.mount(element);
  assert.equal(automatic.previewBackend, "auto");
  assert.equal(automatic.activePreviewBackend, null);
  const jpeg = await page.mount(target(), { previewBackend: "jpeg" });
  const moved = await jpeg.moveTo(target());
  assert.equal(moved.previewBackend, "jpeg");
  assert.equal(calls.findLast(c => c.cmd === "mount_page").layout.texture, false);
  await page.close();
});

test("navigation wrappers perform one dispatch, entries use ids instead of indexes", async () => {
  const page = await fabric.create({ id: "stack", url: "/" });
  const history = await page.history.list();
  const entry = await page.history.current();
  assert.equal(history.entries[0].index, 0);
  assert.equal(entry.index, 1);
  assert.equal(entry.id, 202);
  const start = calls.length;
  await page.back();
  await page.forward();
  await page.reload();
  await page.navigate("/route");
  await page.go("/route");
  await page.go(-3);
  await page.go(entry);
  const commands = calls.slice(start);
  assert.ok(commands.every(c => c.cmd === "navigate_page"));
  assert.deepEqual(commands.map(c => c.action), [
    {offset:-1}, {offset:1}, {offset:0}, {navigate:"/route"}, {navigate:"/route"},
    {offset:-3}, {entry:{id:202,nativeGeneration:77}},
  ]);
  for (const invalid of [Infinity, NaN, 0.5, 2 ** 31])
    await assert.rejects(page.go(invalid), { code: "INVALID_OPTIONS" });
  await assert.rejects(page.go({...entry,generation: -1}), {code:"STALE_HISTORY_ENTRY"});
  await page.history.clear();
  assert.ok((await fabric.listInfo()).some(p=>p.id===page.id));
  await page.dispose();
  await assert.rejects(page.history.list(), {code:"HANDLE_DISPOSED"});
  await assert.rejects(page.history.clear(), {code:"HANDLE_DISPOSED"});
  await fabric.close(page.id);
});

test("one-shot listeners preserve vetoes and event waits clean up", async () => {
  const page = await fabric.create({ id: "events", url: "/" });
  let count = 0;
  await fabric.once("title", () => count++);
  await page.once("beforeClose", () => false);
  channel.onmessage({type:"beforeClose",page:page.info,request:234});
  await tick();
  assert.equal(calls.find(c=>c.request===234).result, false);
  let seen = 0;
  const title = page.waitForEvent("title", {filter:e=>{seen++;return e.value==="two";}});
  await tick();
  for (const value of ["one","two"]) channel.onmessage({type:"title",page:page.info,value});
  assert.equal((await title).value, "two");
  channel.onmessage({type:"title",page:page.info,value:"three"});
  await tick();
  assert.equal(seen,2);
  assert.equal(count,1);
  await assert.rejects(page.waitForEvent("title",{timeout:10}),{code:"TIMEOUT"});
  const abort = new AbortController();
  const pending = page.waitForURL(/next/, {signal:abort.signal});
  abort.abort();
  await assert.rejects(pending,{code:"ABORTED"});
  const closed = page.waitForEvent("closed",{timeout:1000});
  await tick();
  await page.close();
  assert.equal((await closed).type,"closed");
});
