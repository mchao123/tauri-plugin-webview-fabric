# WebView Fabric

[![crates.io 版本](https://img.shields.io/crates/v/tauri-plugin-webview-fabric)](https://crates.io/crates/tauri-plugin-webview-fabric)
[![npm 版本](https://img.shields.io/npm/v/tauri-plugin-webview-fabric)](https://www.npmjs.com/package/tauri-plugin-webview-fabric)

[English](./README.md) · 简体中文

把 Tauri 原生子 WebView 挂到 DOM 容器中，在网页上方显示应用自己的菜单和弹窗，还能把正在运行的页面移到另一个窗口。

**升级到 0.4.0** 请同时升级 npm 和 Rust 包。自定义账号改用 WebView2 命名配置（需 101+），可共享浏览器和 GPU 进程。旧目录不会迁移或删除，升级后需重新登录。页面空闲 5 秒后默认释放原生实例，保留逻辑页面及监听。如需恢复旧版空闲行为，请设置 `keepAlive: 30_000` 和 `idleAction: "close"`。

**0.3.3 修复** 挂载 WebView 后，即使样式表延迟加载或容器切换 CSS 类，自动添加的相对定位也不会覆盖容器的定位样式。

**0.3.2 修复** 遮挡出现和消失时，共享纹理预览沿用同一条视频轨道，减少切换闪烁，并修复原生 WebView 仍盖住弹层的问题。

**0.3.0 新版** 默认在遮挡时优先使用 GPU 共享纹理，不支持时自动回退到 JPEG。升级时请同时更新 npm 和 Rust 包。每次获取页面都会返回独立句柄，比较页面身份请使用 `id` 和 `generation`。

![圆角 WebView 显示 GitHub 上的 Tauri 仓库，外层 DOM 面板一半覆盖网页，另一半伸出右边界。](./docs/github-overlay.png)

_Windows WebView2 实拍。圆角区域是加载 GitHub 的子 WebView，浮动面板来自外层页面。_

## 功能

- **让菜单和弹窗盖住网页。** 当上层元素遮挡网页或滚动容器裁剪网页时，插件在 DOM 中显示实时预览并转发输入。遮挡解除后恢复原生显示。
- **跟随容器布局。** 自动同步位置、尺寸、像素比和 CSS 圆角。完全离屏时暂停预览刷新。
- **跨窗口复用页面。** 在另一个窗口挂载相同 ID，即可接管正在运行的 WebView。正常关闭窗口时，页面优先回到原来的容器。
- **用 Rust 和 TypeScript 管理同一批页面。** 通过进程内唯一 ID 查询页面、控制导航、监听变化和设置空闲回收时间。

## 兼容性

WebView Fabric 目前**仅支持 Windows 桌面应用**，需要使用 Tauri 的 **Wry** 运行时，并安装 Microsoft Edge **WebView2 Runtime**。以 macOS、Linux、Android 或 iOS 为目标构建时，插件会在编译阶段报错。

| 依赖 | 声明的版本范围 | 已测试版本 |
| --- | --- | --- |
| Rust `tauri` | `>=2.13.0, <3.0.0` | `2.13.0` |
| 前端 `@tauri-apps/api` | `^2.13.0` | `2.13.0` |

插件已启用 Tauri 的 `unstable` 特性来调用多 WebView API。即使只在 2.x 系列内升级 Tauri，也建议重新测试浮层遮挡和跨窗口迁移。

## 试试半遮挡效果

在外层页面中，让面板和挂载容器成为**兄弟元素**。将面板中心对齐 WebView 的右边界，只给挂载容器设置网页圆角，面板就能一半覆盖网页、一半露在外面。

```html
<div class="workspace">
  <div id="github"></div>
  <aside class="panel" hidden>这个面板来自外层页面。</aside>
</div>
<button id="toggle">切换面板</button>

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

挂载容器内的普通子元素（例如加载占位）位于网页下方，不触发遮挡。预览层在容器内置顶，挂载期间会按需设置 `isolation: isolate`。需要覆盖网页的菜单和弹窗请放在容器外。原生与预览模式均读取容器的 `border-radius`。预览时默认同步主文档及同源、跨域和嵌套 HTTP(S) iframe 的 CSS 光标关键字。各层仅转发当前悬停框架的光标，无需开启业务消息桥或配置 `allowedOrigins`。图片光标使用备用关键字，`auto` 按元素类型近似判断。

自动遮挡检测使用 `IntersectionObserver`，约有 100 ms 延迟。带动画的弹窗可以在打开前调用 `await mount.setDisplayMode("preview")`，关闭后调用 `await mount.setDisplayMode("auto")`。通过 `mount.presentation` 查看当前展示状态 `native`、`preview` 或 `hidden`。

### 预览后端

```ts
const mount = await page.mount(element, {
  displayMode: "auto",
  previewBackend: "auto",
});
```

指定 `displayMode: "auto"` 时，无遮挡就显示原生 WebView。启用共享纹理后，插件复用 Canvas 预览的 WebView2 截图接口，只截取子 WebView，在后台解码 JPEG 并上传到同一条纹理流。目标为 15 FPS，处理较慢时跳过错过的更新。选择 `previewBackend: "jpeg"` 可关闭原生显示期间的截图。

遮挡或裁剪时，插件将子 WebView 移到离屏窗口，切换捕获源并解除 15 FPS 限制。正常切换保留同一视频轨道，挂载元素完全移出视口、使用 `visibility: hidden`、自身或祖先透明度为零时，插件会释放纹理流，保留网页和挂载。需要立即释放原生实例时，创建页面时设置 `keepAlive: false`，然后调用 `await mount.unmount()`，再次挂载会重新加载。原生捕获不可用时，进入预览再尝试启动离屏捕获。需要持续预览时使用 `displayMode: "preview"`。

- `auto`（默认）优先共享纹理，接口不可用、启动失败或视频轨道结束时回退到 JPEG。
- `texture` 强制共享纹理，失败时报告 `TEXTURE_UNAVAILABLE`，不会切换到 JPEG。
- `jpeg` 使用原有的 JPEG 和 Canvas 路径。

`mount.previewBackend` 是配置值，`moveTo()` 会保留它。`mount.activePreviewBackend` 是正在使用的 `"texture"` 或 `"jpeg"`，无活动预览时为 `null`。强制纹理时，显式请求预览的 Promise 可能拒绝。自动遮挡触发的失败通过 `WebviewFabric.on("error", handler)` 报告，预览隐藏，遮挡解除后恢复原生显示。

同一 UI 线程的纹理流共享 D3D11 设备和即时上下文。每路离屏预览独立使用 1 帧采集缓冲，最多分配 3 张输出纹理。若三张纹理均被占用，插件会跳过本帧。GPU 预览直接提交采集到的新帧，不比对画面、不保留采集帧用于重发。连续 500 毫秒没有提交新帧后，下次定时检查会尝试将输出纹理缩至 1 张。浏览器仍在使用的纹理会保留。完全隐藏后停止写入，释放纹理流，不等待 5 秒保活期。

共享纹理依赖 Windows Graphics Capture、D3D11 视频处理和 WebView2 实验性 TextureStream 接口。使用 MSVC、C++20 和带 C++/WinRT 的 Windows SDK 构建。编译时无法启用纹理时，默认策略仍可使用 JPEG。NV12 转换可能影响彩色细字。

支持纹理的构建会在插件 `init()` 时检查进程环境变量 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`。只有变量未设置时才写入 `--enable-features=msWebView2TextureStream`，影响进程中随后创建的 WebView2 环境。已有自定义参数的应用需在创建第一个 WebView2 环境前自行合并此开关。

## 安装与接入

在 Tauri 应用根目录安装前端和 Rust 两个包。

```sh
npm install @tauri-apps/api@^2.13.0 tauri-plugin-webview-fabric@^0.4.1
cargo add --manifest-path src-tauri/Cargo.toml tauri-plugin-webview-fabric@0.4.1
```

本地开发时，先在插件目录执行 `npm ci`，再用本地目录安装 npm 依赖，并在 `src-tauri/Cargo.toml` 中通过 `path` 引用插件。

在 Builder 注册 `.plugin(tauri_plugin_webview_fabric::init())`。默认权限允许查询、控制和关闭进程中的所有页面，只授权可信本地 WebView。将示例标签换成实际标签。

```json
{
  "identifier": "fabric-windows",
  "webviews": ["main", "reader"],
  "permissions": ["core:default", "webview-fabric:default"]
}
```

## 跨窗口复用页面

另一个窗口只需获取并挂载。

```ts
import { WebviewFabric } from "tauri-plugin-webview-fabric";

const page = await WebviewFabric.get("github");
const mount = await page.mount(document.querySelector<HTMLElement>("#reader")!);
```

- 新挂载成功时旧挂载暂停，旧页面句柄仍可导航或关闭同一个页面。迁移允许短暂空白。正常关闭窗口时优先返回最近仍有效的历史容器。
- 组件清理时调用 `await mount.unmount()`。清理旧挂载只取消它的回退资格。移除容器后下一帧仍未连接会自动清理。零尺寸只暂停展示。
- 在同一窗口换位置时用 `const next = await mount.moveTo(element)`，后续使用返回的新挂载。旧挂载释放。同一容器同时只能登记一个挂载。
- `await page.close()` 关闭整个页面。之后复用相同 ID 会生成新实例，旧句柄无法控制它。

## 创建、回收和导航

`create` 严格创建，重复 ID 抛出 `DUPLICATE_ID`。`getOrCreate` 并发去重，按规范化后的全部创建参数校验配置，冲突返回 `CONFIG_CONFLICT`。`get(id)`、`has(id)`、`list()`、`close(id)` 用于查询和管理。

默认按需启动原生 WebView。接受 HTTP(S) 和以 `/` 开头的本地应用路径（如 `/settings.html`），拒绝弹出新窗口。应用负责限制可访问的网址。

在 `create` 或 `getOrCreate` 时选择用户配置。升级后如需继续共享主窗口登录状态，请显式传入 `profile: "main"`。

```ts
const url = "https://example.com";
await WebviewFabric.create({ id: "guest", url }); // ephemeral
await WebviewFabric.create({ id: "shared", url, profile: "main" });
await WebviewFabric.create({ id: "work", url, profile: { custom: "work" } });
```

- 省略或传 `"ephemeral"` 时，每个原生 WebView 使用独立 InPrivate 配置。移动和保活期间保留会话，销毁后重建使用新配置。需要 WebView2 101+。浏览数据由内核管理，插件不扫描或删除一次性目录。WebView2 仍可能保留运行文件和配置目录。
- `"main"` 共享主窗口的同源 Cookie 和本地存储。优先选择配置中标签为 `main` 的窗口，否则使用配置中的首个窗口。首次启动原生实例时该窗口必须存在。
- `{ custom: "work" }` 使用应用默认数据目录中的 WebView2 命名配置（需 WebView2 101+）。同名共享登录状态，不同名称隔离 Cookie 和本地存储，同时可共享浏览器和 GPU 进程。**破坏性变更**：旧版独立目录不会自动迁移或删除，升级后需重新登录。名称限 1–64 个英文字母、数字、下划线或连字符，区分大小写。

**管理 Cookie**

```ts
const key = { name: "theme", path: "/" };
await page.setCookie({ ...key, value: "dark", sameSite: "lax" });
const theme = await page.getCookie(key);
await page.deleteCookie(key);
```

使用 `page.getCookie("theme")` 按名称查询，也可传入包含域名和路径的对象精确筛选。同名时优先返回匹配路径最长的可见项，找不到或只有 HttpOnly 项时返回 `null`（Rust 返回 `None`）。WebView2 仍会获取当前 URL 匹配的 Cookie，Rust 仅通过 IPC 返回一条结果。原生读取等待超过 10 秒会返回 `COOKIE_QUERY_TIMEOUT`。

Rust 的 `Fabric` 直接使用 Tauri 的 WebView2 原生 Cookie 接口，TS 通过 IPC 调用，无需执行页面脚本。以下权限均默认关闭，请按需授予可信宿主。

`webview-fabric:allow-list-cookies`, `webview-fabric:allow-get-cookie`, `webview-fabric:allow-set-cookie`, `webview-fabric:allow-delete-cookie`

页面需有已提交的 HTTP(S) 文档。查询返回匹配当前 URL 的非 HttpOnly Cookie。写入和删除限定当前主机和匹配当前 URL 的路径，默认路径为 `/`。HTTPS 默认启用 `secure`，`sameSite` 默认 `lax`。省略 `expires` 创建会话 Cookie，持久化时传 Unix 毫秒时间戳，原生精度为秒。TS 可传 `{ documentId }` 指定目标文档。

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

为可信宿主单独授权 `webview-fabric:allow-clear-profile-cookies` 后，可调用 `await page.clearProfileCookies()`，Rust 端对应 `fabric.clear_profile_cookies(&info.options.id, info.generation).await?`。此操作要求原生 WebView 已创建，会清除该配置下**所有站点的 Cookie**，包括 HttpOnly，保留 localStorage。使用 `main` 时主窗口也可能退出登录。

**清理自定义用户数据**

为可信窗口的 capability 单独添加 `webview-fabric:allow-clear-custom-profile`，然后调用以下方法。Rust 端可调用 `Fabric::new(app).clear_custom_profile("work").await?`。

```ts
await WebviewFabric.clearCustomProfile("work");
```

打开时通过 WebView2 清除所有共享该配置的页面的浏览数据，等待内核完成，保持页面挂载。页面内存中的登录界面可能需要刷新，运行中的脚本也可能再次写入数据。关闭后清理已有配置需要可用宿主窗口，插件会临时创建空白 WebView 清除浏览数据，保留配置目录。旧版独立目录不受影响。其他进程独占时可能返回 `PROFILE_IN_USE`。此方法只接受自定义名称，不会清理主窗口或一次性会话。

| keepAlive    | 无挂载时的行为                                                       |
| ------------ | -------------------------------------------------------------------- |
| 省略或正整数 | 默认 5000 毫秒（5 秒）。原生实例空闲后开始计时，挂载成功取消计时 |
| false 或 0   | 卸载后立即执行空闲回收，允许先创建再挂载                               |
| true         | 保留到显式关闭或进程结束                                             |

没有历史容器时，正常关闭窗口会将页面暂存到其他可用窗口。隐藏的页面仍可能播放音频。最后一个窗口关闭会释放原生实例。如果应用自行阻止进程退出，再次挂载会重新加载初始 URL，网页内存、表单和历史记录不会恢复。直接销毁窗口会跳过关闭请求钩子和迁移。进程退出后不持久化。

`page.navigate(url)` 和 `reload()` 可以唤醒原生实例。无实例时 `stop()` 直接完成。可用 `canGoBack` 和 `canGoForward` 判断历史导航是否可用。导航命令完成不代表加载完成。读取 `page.state`、`page.url`、`page.title`、`page.loading` 或 `page.info` 查看状态。

### 导航与浏览历史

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

`go(url)` 等同于 `navigate(url)`。数字表示相对偏移，`go(-2)` 后退两条，`go(0)` 刷新。`back()`、`forward()`、`reload()` 分别调用 `go(-1)`、`go(1)`、`go(0)`。这些方法均可传入 `{ waitUntil, timeout, signal }`，指定等待阶段后返回 `NavigationResult`。

`index` 从 0 开始，仅用于当前快照。点击列表项时传入完整记录 `page.go(entry)`，即使 URL 重复也能定位。切换页面或重建原生实例后使用旧记录会收到 `STALE_HISTORY_ENTRY`。记录已离开历史栈或偏移越界时返回 `HISTORY_UNAVAILABLE`。监听 `historyChanged` 后可重新读取列表。

`history.clear()` 只保留当前页，前进和后退记录都会清除。加载期间调用会收到 `PAGE_BUSY`，请先等待 `load`。同一页面的所有窗口共享原生历史，实例回收后历史重置。需要跨挂载保留历史时，请使用 `acquire()` 或 `keepAlive: true`。

Rust 端使用 `fabric.get_history(id, generation)`、`clear_history(id, generation)`、`go(id, generation, offset)` 和 `go_to_entry(id, generation, snapshot.native_generation, entry.id)`。Rust 的下标来自 `snapshot.entries.iter().enumerate()`。

### 等待、页面控制与资源回收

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

- 页面和全局的 `once()` 均返回注销函数。用 `page.waitForEvent("title", { filter: e => !!e.value })` 等待下一次匹配事件。等待方法默认超时 30 秒，支持 `signal`。
- `waitForURL` 匹配完整 URL 字符串或正则表达式。`waitForSelector` 支持 `attached`、`detached`、`visible`（默认）、`hidden`。`waitForFunction` 在文档内反复执行独立函数，直到返回真值。后两者返回 `Promise<void>`。
- `getZoomFactor()` 和 `isMuted()` 读取当前值。`focus()` 需要活跃挂载。`screenshot()` 返回当前视口的 `Uint8Array`，默认 PNG，JPEG 支持 0–100 的 `quality`。
- `WebviewFabric.listInfo()` 只返回快照。`releaseNative()` 保留逻辑页面，挂载、加载或持有保活凭证时返回 `PAGE_BUSY`。`recover()` 仅重建已崩溃的页面，恢复后按需重新挂载。
- 为可信宿主单独授予 `webview-fabric:allow-clear-browsing-data` 后可调用 `await page.clearBrowsingData({ types: ["cache", "localStorage"] })`。可选 `cache`（磁盘缓存）、`cookies`、`localStorage`、`indexedDB`。操作影响当前原生配置的**所有站点和共享窗口**。

## 后台任务与脚本

**从 0.2.0 升级**时请用 `id` 和 `generation` 比较页面身份。每次 `create`、`get`、`getOrCreate` 和 `list` 都返回独立句柄。同代句柄共享导航和状态。组件退出时调用 `dispose()`，只撤销本句柄的监听、钩子、挂载、动态脚本和保活凭证。已释放句柄的新操作会收到 `HANDLE_DISPOSED`。全局监听需单独注销。`page.close()` 和 `WebviewFabric.close(id, { generation })` 都会关闭所有窗口共享的页面。

有效挂载、任务凭证和进行中的加载会阻止空闲回收。每次 `acquire()` 返回独立、可重复调用的释放函数。默认的 `idleAction: "release-native"` 仅释放原生实例，保留逻辑页面及监听。再次挂载会重新加载初始 URL。业务对象删除时请显式调用 `page.close()`。如需恢复旧版自动关闭整个页面的行为，请设置 `idleAction: "close"`。可监听 `nativeCreated` 和 `nativeDestroyed`，通过 `page.nativeGeneration` 判断实例是否重建。后台运行需要至少一个可用宿主窗口。`preload: true` 会立即后台加载，需使用正数或永久保活。需要接收首次加载消息时保持默认懒加载，先订阅再唤醒。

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

用 `navigate(url, { waitUntil: "dom-ready", signal })` 等待指定导航。支持 `committed`、`dom-ready` 和 `load` 三个阶段。刷新会更换文档标识，同文档路由跳转则保留它。传入 `documentId` 可防止脚本在替换后的文档中执行。`eval(source)` 确认派发，`evaluate(fn, args)` 等待独立函数执行完成。函数不能依赖宿主闭包，参数和结果限 JSON 数据。等待默认超时 30 秒。超时、取消和释放句柄会结束等待，已派发的脚本仍可能继续运行。

只向可信宿主授予插件权限，只执行可信源码。初始化脚本和消息桥分别配置精确 HTTP(S) 来源。消息桥默认关闭，仅支持主文档。初始化脚本通过 `mainFrameOnly: false` 可覆盖允许来源的 iframe。执行时机可选 `document-start`（默认）、`document-ready` 或 `document-end`。`addInitScript` 返回的移除函数仅影响后续文档。消息不重放，发送前应先注册接收方。

## Rust

```rust
use tauri_plugin_webview_fabric::{Fabric, KeepAlive, PageOptions, FabricError};

async fn register(app: &tauri::AppHandle) -> Result<(), FabricError> {
    let fabric = Fabric::new(app);
    fabric.get_or_create(PageOptions {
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

Rust 也提供 `create`、`get`、`has`、`list`、`navigate` 和 `close`。通过 Tauri 的 `Listener` 监听应用事件 `webview-fabric`。DOM 挂载由前端完成。

## 钩子与事件

```ts
const stop = await WebviewFabric.on("moved", (event) =>
  console.log(event.pageId),
);
const off = await page.on("beforeWindowClose", async (event) => {
  // 返回 false 可取消本次关闭。
  return event.detail?.targets?.[0];
});
// 组件清理时
await off();
await stop();
await mount.unmount();
```

- `beforeMount`、`beforeMove`、`beforeClose` 支持异步拒绝。`beforeWindowClose` 仅在当前挂载窗口执行，可返回历史挂载 token。所有窗口可监听 `windowClosing`。同一窗口按注册顺序执行。每个窗口有 5 秒响应时间，返回 false、异常或超时均取消操作。钩子内可读取快照，请勿等待同一页面的其他写操作。
- 订阅 `created`、`mounted`、`moved`、`unmounted`、`closed`、`stateChanged`、`presentationChanged`、`loading`、`url`、`title`、`crashed` 和 `error`。后置监听异常通过 error 报告，已提交操作保持有效。显式操作失败检查 `WebviewError.code`。

## 限制

跨窗口移动时可能短暂空白。浏览器缺少可见性跟踪时只能自动判断裁剪。预览帧可能有延迟，支持鼠标、滚轮、键盘和部分输入法。触摸、系统拖放、受保护视频及复杂输入法未经验证。

## 验证

```sh
cargo test --locked
cargo clippy --all-targets --all-features --locked -- -D warnings
npm test
npm run test:desktop
npm run test:desktop -- --backend
npm run test:desktop -- --fallback
npm run test:desktop -- --many
```

桌面测试使用真实 WebView 和临时本地 HTTP 服务。`--backend` 验证纹理渲染，`--many` 验证 12 路并发生命周期，两者会显示测试窗口。`--fallback` 验证 JPEG 回退。
