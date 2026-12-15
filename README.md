# WebView Fabric

[![crates.io version](https://img.shields.io/crates/v/tauri-plugin-webview-fabric)](https://crates.io/crates/tauri-plugin-webview-fabric)
[![npm version](https://img.shields.io/npm/v/tauri-plugin-webview-fabric)](https://www.npmjs.com/package/tauri-plugin-webview-fabric)

English · [简体中文](./README.zh-CN.md)

Mount a native Tauri child WebView in a DOM element, draw app UI over it, and move the same running page between windows.

**Upgrading to 0.4.0** Upgrade the npm package and Rust crate together. Custom accounts now use named WebView2 profiles (101+) that can share browser and GPU processes. Sign in again after upgrading. Legacy directories remain untouched. Idle pages now release their native view after 5 seconds and keep the logical page and listeners. To restore the previous idle behavior, set `keepAlive: 30_000` and `idleAction: "close"`.

**Fixed in 0.3.3** Mounting a WebView now preserves container positioning even when CSS loads or classes change after mounting.

**Fixed in 0.3.2** Shared texture previews keep the same video track as overlays appear and disappear. This reduces flicker during transitions and fixes cases where the native WebView remained above an overlay.

**New in 0.3.0** — Covered views now prefer GPU shared textures and fall back to JPEG automatically. Upgrade the npm package and Rust crate together. Each lookup returns an independent handle, so compare `id` and `generation` to identify the same page.

![A rounded WebView showing the Tauri repository on GitHub. Half of a panel from the parent DOM covers the WebView and half extends beyond its right edge.](./docs/github-overlay.png)

_Captured on Windows with WebView2. The rounded GitHub view is a child WebView. The floating panel belongs to the parent document._

## What it does

- **Keep menus and dialogs on top.** When an overlay covers the child or a scroll container clips it, Fabric shows a live preview in the DOM and forwards input. It restores native rendering when the view is clear.
- **Follow the layout.** The view tracks the container’s position, size, pixel ratio and CSS corner radii. Preview updates pause when the view is offscreen.
- **Move a running page.** Mount the same page ID in another window to take over the existing WebView. Closing that window normally brings the page back to its previous container.
- **Manage pages from Rust or TypeScript.** Share a process-wide page registry, navigate, observe changes and choose how long unused pages stay alive.

## Compatibility

WebView Fabric currently supports **Windows desktop only**. It requires Tauri’s **Wry** runtime and the Microsoft Edge **WebView2 Runtime**. Builds targeting macOS, Linux, Android or iOS fail at compile time.

| Dependency | Declared version range | Tested version |
| --- | --- | --- |
| Rust `tauri` | `>=2.13.0, <3.0.0` | `2.13.0` |
| JavaScript `@tauri-apps/api` | `^2.13.0` | `2.13.0` |

The plugin enables Tauri’s `unstable` feature for the multi-WebView API. When upgrading Tauri, test overlays and cross-window moves even within the 2.x series.

## Try the overlay

In the parent document, put the panel **beside** the mount element. Position its center on the WebView’s right edge. Only the WebView container gets rounded clipping, so the outer half of the panel stays visible.

```html
<div class="workspace">
  <div id="github"></div>
  <aside class="panel" hidden>This panel belongs to the parent DOM.</aside>
</div>
<button id="toggle">Toggle panel</button>

<style>
  .workspace {
    position: relative;
    padding-right: 160px;
    background: #11192a;
  }
  #github {
    height: 560px;
    border-radius: 28px;
  }
  .panel {
    position: absolute;
    z-index: 1;
    top: 50%;
    right: 160px;
    transform: translate(50%, -50%);
    box-sizing: border-box;
    width: 320px;
    padding: 28px;
    border-radius: 20px;
    background: #1d2944;
    color: white;
    box-shadow: 0 16px 40px #08132755;
  }
</style>
```

```ts
import { WebviewFabric } from "tauri-plugin-webview-fabric";

const page = await WebviewFabric.getOrCreate({
  id: "github",
  url: "https://github.com/tauri-apps/tauri",
});
const mount = await page.mount(document.querySelector<HTMLElement>("#github")!);

const panel = document.querySelector<HTMLElement>(".panel")!;
document.querySelector("#toggle")!.addEventListener("click", () => {
  panel.hidden = !panel.hidden;
});
```

Ordinary descendants such as loading placeholders stay behind the WebView and do not trigger preview. The preview layer sits at the top of the mount’s local stacking context. Fabric applies `isolation: isolate` when needed during mounting. Place menus and dialogs outside the mount. Both modes use the mount’s `border-radius`. Preview mirrors CSS cursor keywords on mouse movement in the main document and in same-origin, cross-origin and nested HTTP(S) iframes. Only the hovered frame relays its cursor. This works by default without enabling messaging or configuring `allowedOrigins`. Image cursors use their fallback keyword and `auto` is approximated.

Automatic detection uses `IntersectionObserver` and can take about 100 ms. For an animated dialog, call `await mount.setDisplayMode("preview")` before opening it and `await mount.setDisplayMode("auto")` after closing it. Check `mount.presentation` for `native`, `preview` or `hidden`.

### Preview backends

```ts
const mount = await page.mount(element, {
  displayMode: "auto",
  previewBackend: "auto",
});
```

`displayMode: "auto"` keeps the native WebView visible while unobstructed. With shared textures, the plugin uses the same WebView2 snapshot API as the Canvas preview to capture only the child WebView. A worker decodes each JPEG for upload to the existing texture stream. Updates target 15 FPS and skip missed intervals. Choose `previewBackend: "jpeg"` to disable snapshots during native display.

When covered or clipped, the child WebView moves to an offscreen window and capture switches to that window without the 15 FPS limit. Normal transitions retain the same video track. Fabric releases the texture stream and keeps the page mounted when the mount leaves the viewport, has `visibility: hidden`, or has zero opacity on itself or an ancestor. To release the native view immediately, create the page with `keepAlive: false` and call `await mount.unmount()`. Remounting reloads the page. If native capture is unavailable, the plugin tries offscreen capture when preview starts. Use `displayMode: "preview"` for a persistent preview.

- `auto` (default) prefers shared textures and falls back to JPEG when unavailable, on startup failure or when the video track ends.
- `texture` requires shared textures and reports `TEXTURE_UNAVAILABLE` on failure. It never falls back to JPEG.
- `jpeg` uses the existing JPEG and Canvas path.

`mount.previewBackend` holds the configured policy across `moveTo()`. Read `mount.activePreviewBackend` for the current backend (`"texture"`, `"jpeg"` or `null` when inactive). With forced textures, explicit preview requests can reject. If automatic occlusion triggers a failure, Fabric reports it through `WebviewFabric.on("error", handler)` and hides the preview. Native display resumes when the mount is clear.

Texture streams on the same WebView2 UI thread share a D3D11 device and immediate context. Each stream owns its frame pool and output textures. The plugin releases its device reference when the last stream closes. Each offscreen preview uses one capture buffer and up to three output textures. Fabric skips a frame if all three outputs are busy and retires returned textures on resize. GPU previews submit new capture frames directly without comparing pixels or retaining a frame for replay. After 500 ms without a submission, the next timer check tries to trim the pool to one output. Textures still in use by the browser are retained. Hiding the mount stops submissions and releases the stream immediately, independently of the five-second idle delay.

Shared textures require Windows Graphics Capture, D3D11 video processing and the experimental WebView2 TextureStream API. Build with MSVC, C++20 and a Windows SDK with C++/WinRT. The default policy can still use JPEG when texture support fails to compile. NV12 conversion may affect fine colored text.

In texture-enabled builds, plugin `init()` sets the process-wide `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` to `--enable-features=msWebView2TextureStream` only when unset. This affects subsequent WebView2 environments in the process. Apps with custom arguments must merge the feature switch before creating the first WebView2 environment.

## Installation

From the Tauri app root, install both packages.

```sh
npm install @tauri-apps/api@^2.13.0 tauri-plugin-webview-fabric@^0.4.1
cargo add --manifest-path src-tauri/Cargo.toml tauri-plugin-webview-fabric@0.4.1
```

For local development, run `npm ci` in the plugin checkout. Use its directory as the npm dependency and a Cargo path dependency in `src-tauri/Cargo.toml`.

Register `.plugin(tauri_plugin_webview_fabric::init())` on your Tauri builder. Grant the default capability only to trusted local WebViews. It allows them to inspect, navigate and close **all** managed pages. Replace the example labels with your own.

```json
{
  "identifier": "fabric-windows",
  "webviews": ["main", "reader"],
  "permissions": ["core:default", "webview-fabric:default"]
}
```

## Move a page between windows

Run this in a second app window with its own `#reader` element. Fabric handles the handoff. The first window’s page handle still works.

```ts
import { WebviewFabric } from "tauri-plugin-webview-fabric";

const page = await WebviewFabric.get("github");
const mount = await page.mount(document.querySelector<HTMLElement>("#reader")!);
```

One page has one active mount. A previous mount remains eligible for automatic return until its element is removed or you call `await mount.unmount()`. Releasing an old mount never detaches the current one. Within a window, use `const next = await mount.moveTo(element)` and keep the returned mount. Give each mount its own unpadded container with a nonzero size.

## Page lifetime

`create` registers a logical page. Native creation is lazy by default. `getOrCreate` atomically reuses an ID if all normalized creation options match. Conflicts return `CONFIG_CONFLICT`. Use `get(id)`, `has(id)`, `list()` and `close(id)` to manage the registry.

Select a profile in `create` or `getOrCreate`. To keep sharing the main login after upgrading, pass `profile: "main"` explicitly.

```ts
const url = "https://example.com";
await WebviewFabric.create({ id: "guest", url }); // ephemeral
await WebviewFabric.create({ id: "shared", url, profile: "main" });
await WebviewFabric.create({ id: "work", url, profile: { custom: "work" } });
```

- Omit `profile` or pass `"ephemeral"` for a separate InPrivate profile per native WebView (WebView2 101+). Moves and keep-alive preserve the session. Rebuilding uses a fresh profile. WebView2 manages private browsing data and can retain runtime files and profile directories. The plugin does not scan or delete them.
- `"main"` shares same-origin cookies and local storage with the configured `main` window, falling back to the first configured window. It must exist at native startup.
- `{ custom: "work" }` uses a named WebView2 profile in the default app data directory (WebView2 101+). Identical names share data. Different names isolate cookies and local storage while allowing browser and GPU process sharing. **Breaking change** — Existing per-account directories are neither migrated nor deleted. Sign in again after upgrading. Use 1 to 64 ASCII letters, digits, underscores or hyphens. Names are case-sensitive.

**Manage cookies**

```ts
const key = { name: "theme", path: "/" };
await page.setCookie({ ...key, value: "dark", sameSite: "lax" });
const theme = await page.getCookie(key);
await page.deleteCookie(key);
```

Use `page.getCookie("theme")` for name lookup or pass a key with optional domain and path filters. The longest matching path wins. Missing or HttpOnly cookies return `null` (Rust `None`). WebView2 still fetches cookies for the current URL. Rust sends only one match across IPC. Native reads time out after 10 seconds with `COOKIE_QUERY_TIMEOUT`.

Rust's `Fabric` uses Tauri's native WebView2 cookie APIs. TypeScript calls Rust through IPC without executing page scripts. Grant trusted hosts only the permissions needed from `webview-fabric:allow-list-cookies`, `webview-fabric:allow-get-cookie`, `webview-fabric:allow-set-cookie`, `webview-fabric:allow-delete-cookie`. Each is disabled by default.

A committed HTTP(S) document is required. Listing returns non-HttpOnly cookies matching its URL. Writes and deletions target the current host and a matching path (default `/`). HTTPS defaults to `secure` and SameSite defaults to `lax`. Omit `expires` for a session cookie or pass Unix milliseconds with native second precision. TypeScript accepts `{ documentId }` to pin the document.

```rust
use tauri_plugin_webview_fabric::{CookieKey, PageCookie};

let info = fabric.get("work").await?;
let id = &info.options.id;
if let Some(doc) = info.document.document_id.as_deref() {
    let key = CookieKey { name: "theme".into(), domain: None, path: None };
    let cookie = PageCookie {
        key: key.clone(), value: "dark".into(),
        expires: None, secure: None, same_site: None,
    };
    fabric.set_cookie(id, info.generation, doc, cookie).await?;
    let theme = fabric.get_cookie(id, info.generation, doc, key.clone()).await?;
    fabric.delete_cookie(id, info.generation, doc, key).await?;
}
```

Grant `webview-fabric:allow-clear-profile-cookies` separately to a trusted host for `await page.clearProfileCookies()` (Rust `fabric.clear_profile_cookies(&info.options.id, info.generation).await?`). This requires a live WebView and clears **all sites' cookies**, including HttpOnly, across the entire profile. A shared main window can be signed out too. Local storage remains intact.

**Clear custom profile data**

Grant `webview-fabric:allow-clear-custom-profile` to a trusted window's capability. From Rust use `Fabric::new(app).clear_custom_profile("work").await?`.

```ts
await WebviewFabric.clearCustomProfile("work");
```

For open profiles this waits for WebView2 to clear browsing data across all pages sharing that profile. Pages stay mounted. In-memory state may require a reload and scripts can write new data. Clearing an existing closed profile requires a host window. Fabric temporarily opens a blank WebView to clear browsing data and retains the profile directory. Legacy directories are untouched. Another process may cause `PROFILE_IN_USE`. Only custom names are accepted. Main and private sessions are unaffected.

| `keepAlive`                | When the page has no active mount                                                          |
| -------------------------- | ------------------------------------------------------------------------------------------ |
| Omitted or positive number | Default 5,000 ms. The timer starts when the native view becomes idle. Mounting cancels it. |
| `false` or `0`             | Run the idle action immediately on unmount. The initial mount can still happen. |
| `true`                     | Retain until explicit close or process exit.                                               |

`await page.close()` releases the whole page. Reusing its ID creates a new instance. Hidden pages may continue playing audio.

On a normal window close, Fabric tries the most recent valid container, then parks the page in another available window. Closing the last window releases the native instance. If the app keeps the process alive, the next mount reloads the initial URL. In-memory state, form entries and browsing history are lost. Direct window destruction bypasses the close request and handoff.

## Background tasks and scripts

**Migration from 0.2.0** — Every create, get, getOrCreate and list entry has its own handle. Compare `id` and `generation` for identity. Navigation and snapshots are shared. Dispose each component's handle to remove its listeners, hooks, mounts, dynamic scripts and leases. A disposed handle rejects new work with `HANDLE_DISPOSED`. Global listeners need their own unsubscribe. Both `page.close()` and `WebviewFabric.close(id, { generation })` close the shared page.

A mount, lease or active load prevents idle collection. Each `acquire()` returns an independent, idempotent release function. The default `idleAction: "release-native"` releases the native view and keeps the logical page and listeners. Remounting reloads the initial URL. Call `page.close()` when the business object is deleted. Set `idleAction: "close"` to restore automatic closure of the whole page. Watch `nativeCreated` and `nativeDestroyed` and compare `page.nativeGeneration` to detect rebuilds. A running host window is required. Use `preload: true` for immediate background loading with positive or permanent keep-alive. Leave it off to subscribe before the first load.

```ts
const origin = "https://example.com";
const page = await WebviewFabric.create({
  id: "reader",
  url: origin,
  idleAction: "release-native",
  keepAlive: 5_000,
  messaging: { allowedOrigins: [origin] },
  initializationScripts: [{
    allowedOrigins: [origin],
    source: `
      window.__FABRIC__.on("theme", value => {
        document.documentElement.dataset.theme = value;
        window.__FABRIC__.emit("applied", value);
      });
    `,
    runAt: "document-ready",
  }],
});

try {
  await page.onMessage("applied", message => console.log(message.payload));
  const release = await page.acquire();
  try {
    const { documentId } = await page.waitForLoadState("dom-ready");
    await page.send("theme", "dark", { documentId });
    const count = await page.evaluate(
      async (selector: string) => {
        await document.fonts.ready;
        return document.querySelectorAll(selector).length;
      },
      ["article"],
      { documentId, timeout: 5000 },
    );
    console.log(count);
  } finally {
    await release();
  }
} finally {
  await page.dispose();
}
```

Use `navigate(url, { waitUntil: "dom-ready", signal })` to wait for a specific navigation. Stages are `committed`, `dom-ready` and `load`. A refresh changes the document ID. A same-document route change preserves it. Pass the ID to prevent dispatch into a replacement document. `eval(source)` confirms dispatch. `evaluate(fn, args)` awaits a standalone function with explicit JSON arguments and a JSON result. Waits default to 30 seconds. Timeout, abort and disposal end the wait. Already dispatched code can still run.

Only grant Fabric permissions to trusted host webviews. Use trusted script source. Initialization and messaging have independent, exact HTTP(S) origin lists. Messaging is disabled by default and supports the main document only. Scripts can include allowed iframes with `mainFrameOnly: false`. Choose `document-start` (default), `document-ready` or `document-end`. The release function from `addInitScript` affects future documents. Web messages are live events with no replay. Register the receiver before sending.

## Navigation and events

Use `page.navigate(url)` with HTTP(S) or an app path such as `/settings.html`. The app controls which destinations to allow. New windows are blocked. `navigate()` and `reload()` wake a cold page. `stop()` is a no-op on a cold page. Check `canGoBack` and `canGoForward` before using history. Read `page.state`, `page.url`, `page.title`, `page.loading` or `page.info` to track progress.

```ts
const off = await WebviewFabric.on("moved", (event) =>
  console.log(event.pageId),
);
const guard = await page.on("beforeWindowClose", (event) => {
  return event.detail?.targets?.[0];
});

// On component teardown
await guard();
await off();
await mount.unmount();
```

- `beforeMount`, `beforeMove` and `beforeClose` can veto operations. Only the active window handles `beforeWindowClose` and can select a previous mount token. All subscribed windows can observe `windowClosing`.
- Handlers run in registration order within a window. Returning `false`, throwing or exceeding five seconds cancels the operation. Read snapshots inside hooks and avoid awaiting another write to the same page.
- Listen for `created`, `mounted`, `moved`, `unmounted`, `closed`, `stateChanged`, `presentationChanged`, `loading`, `url`, `title`, `crashed` and `error`. Errors in post-operation handlers do not roll back changes. Check `WebviewError.code` for rejected calls.

### Navigation history

```ts
await page.go("/settings.html", { waitUntil: "load" });
const { entries, currentIndex } = await page.history.list();
for (const entry of entries) {
  console.log(entry.index, entry.title, entry.url, entry.index === currentIndex);
}

const previous = entries[currentIndex - 1];
if (previous) await page.go(previous, { waitUntil: "load" });
const current = await page.history.current();
await page.history.clear();
```

`go(url)` behaves like `navigate(url)`. Numbers are relative offsets. Use `go(-2)` to go back twice. The shortcuts `back()`, `forward()` and `reload()` call `go(-1)`, `go(1)` and `go(0)`. All accept `{ waitUntil, timeout, signal }` and return a `NavigationResult` when a stage is specified.

Indexes start at zero and describe one snapshot. Pass the full entry to `page.go(entry)` to distinguish duplicate URLs. Entries from another page or native instance fail with `STALE_HISTORY_ENTRY`. Missing entries and out-of-range offsets fail with `HISTORY_UNAVAILABLE`. Refresh the list on `historyChanged`.

`history.clear()` keeps the current page and clears both directions. Wait for `load` first to avoid `PAGE_BUSY`. All windows sharing a page share its native history. Releasing the native view resets history. Use `acquire()` or `keepAlive: true` to retain it between mounts.

Rust exposes `fabric.get_history(id, generation)`, `clear_history(id, generation)`, `go(id, generation, offset)` and `go_to_entry(id, generation, snapshot.native_generation, entry.id)`. Use `snapshot.entries.iter().enumerate()` for indexes.

### Waits, page controls and native lifetime

```ts
const off = await page.once("title", event => console.log(event.value));
await page.waitForURL(/settings/, { timeout: 5000 });
await page.waitForSelector("#app", { state: "visible" });
await page.waitForFunction(n => document.links.length >= n, [2]);
await off();

await page.setZoomFactor(1.25);
await page.setMuted(true);
const image = await page.screenshot({ format: "jpeg", quality: 90 });
```

- Page and global `once()` return an unsubscribe function. Use `page.waitForEvent("title", { filter: e => !!e.value })` for the next matching event. Waits default to 30 seconds and accept a cancellation `signal`.
- `waitForURL` matches a full URL string or a regular expression. Selector states are `attached`, `detached`, `visible` (default) and `hidden`. `waitForFunction` runs a standalone predicate in the document until it returns a truthy value. Both DOM waits return `Promise<void>`.
- Read current values with `getZoomFactor()` and `isMuted()`. Focus requires an active mount. `screenshot()` returns the viewport as a PNG `Uint8Array` by default. JPEG accepts `quality` from 0 to 100.
- `WebviewFabric.listInfo()` returns snapshots only. `releaseNative()` preserves the logical page and rejects with `PAGE_BUSY` during loading or while mounted or leased. Use `recover()` on a crashed page and remount as needed.
- Grant `webview-fabric:allow-clear-browsing-data` separately to trusted hosts for `await page.clearBrowsingData({ types: ["cache", "localStorage"] })`. Select `cache` (disk cache), `cookies`, `localStorage` or `indexedDB`. Clearing affects **every site and window sharing the live profile**.

## Rust API

Use the same ID and options as the frontend. DOM mounting stays in JavaScript.

```rust
use tauri_plugin_webview_fabric::{Fabric, FabricError, KeepAlive, PageOptions};

async fn register(app: &tauri::AppHandle) -> Result<(), FabricError> {
    Fabric::new(app).get_or_create(PageOptions {
        id: "github".into(),
        url: "https://github.com/tauri-apps/tauri".into(),
        keep_alive: KeepAlive::default(),
        profile: Default::default(),
        preload: false,
        idle_action: Default::default(),
        initialization_scripts: vec![],
        messaging: None,
    }).await?;
    Ok(())
}
```

`Fabric` also exposes `create`, `get`, `has`, `list`, `navigate` and `close`. Listen for `webview-fabric` with Tauri’s `Listener`.

## Limitations and tests

Preview frames can lag. Without visibility tracking, automatic detection only covers clipping. Mouse, wheel, keyboard and some IME input are forwarded. Touch, system drag and drop, protected video and complex IME input are unverified. Moving between windows may briefly blank the view.

```sh
cargo test --locked
cargo clippy --all-targets --all-features --locked -- -D warnings
npm test
npm run test:desktop
npm run test:desktop -- --backend
npm run test:desktop -- --fallback
npm run test:desktop -- --many
```

The desktop tests use real WebViews and a temporary local HTTP server. The texture checks (`--backend`) and 12-view lifecycle test (`--many`) show a test window. Use `--fallback` to verify JPEG fallback.
