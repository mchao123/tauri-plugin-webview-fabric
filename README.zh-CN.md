# WebView Fabric

[![crates.io 版本](https://img.shields.io/crates/v/tauri-plugin-webview-fabric)](https://crates.io/crates/tauri-plugin-webview-fabric)
[![npm 版本](https://img.shields.io/npm/v/tauri-plugin-webview-fabric)](https://www.npmjs.com/package/tauri-plugin-webview-fabric)

[English](./README.md) · 简体中文

把 Tauri 原生子 WebView 挂到 DOM 容器中，在网页上方显示应用自己的菜单和弹窗，还能把正在运行的页面移到另一个窗口。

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

自动遮挡检测使用 `IntersectionObserver`，约有 100 ms 延迟。带动画的弹窗可以在打开前调用 `await mount.setDisplayMode("preview")`，关闭后调用 `await mount.setDisplayMode("auto")`。通过 `mount.presentation` 查看当前展示状态 `native`、`preview` 或 `hidden`。

## 安装与接入

在 Tauri 应用根目录安装前端和 Rust 两个包。

```sh
npm install @tauri-apps/api@^2.13.0 tauri-plugin-webview-fabric@^0.2.0
cargo add --manifest-path src-tauri/Cargo.toml tauri-plugin-webview-fabric@0.2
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

`create` 严格创建，重复 ID 抛出 `DUPLICATE_ID`。`getOrCreate` 并发去重，按初始 URL、`profile` 和 `keepAlive` 校验配置，冲突返回 `CONFIG_CONFLICT`。`get(id)`、`has(id)`、`list()`、`close(id)` 用于查询和管理。

创建时只登记逻辑页面，首次挂载才启动原生 WebView。接受 HTTP(S) 和以 `/` 开头的本地应用路径（如 `/settings.html`），拒绝弹出新窗口。应用负责限制可访问的网址。

在 `create` 或 `getOrCreate` 时选择用户配置。升级后如需继续共享主窗口登录状态，请显式传入 `profile: "main"`。

```ts
const url = "https://example.com";
await WebviewFabric.create({ id: "guest", url }); // ephemeral
await WebviewFabric.create({ id: "shared", url, profile: "main" });
await WebviewFabric.create({ id: "work", url, profile: { custom: "work" } });
```

- 省略或传 `"ephemeral"` 时，每个原生 WebView 使用独立 InPrivate 配置。移动和保活期间保留会话，销毁后重建使用新配置。需要 WebView2 101+。浏览数据由内核管理，插件不扫描或删除一次性目录。WebView2 仍可能保留运行文件和配置目录。
- `"main"` 共享主窗口的同源 Cookie 和本地存储。优先选择配置中标签为 `main` 的窗口，否则使用配置中的首个窗口。首次挂载时该窗口必须存在。
- `{ custom: "work" }` 持久化到应用本地数据目录下的 `webview-fabric/profile-work`。同名共享，不同目录隔离。名称限 1–64 个英文字母、数字、下划线或连字符，区分大小写。

**清理自定义用户数据**

为可信窗口的 capability 单独添加 `webview-fabric:allow-clear-custom-profile`，然后调用以下方法。Rust 端可调用 `Fabric::new(app).clear_custom_profile("work").await?`。

```ts
await WebviewFabric.clearCustomProfile("work");
```

打开时通过 WebView2 清除所有共享该配置的页面的浏览数据，等待内核完成，保持页面挂载。页面内存中的登录界面可能需要刷新，运行中的脚本也可能再次写入数据。关闭后调用会删除该自定义数据目录，目录不存在时直接成功。其他进程独占时可能返回 `PROFILE_IN_USE`。此方法只接受自定义名称，不会清理主窗口或一次性会话。

| keepAlive    | 无挂载时的行为                                                       |
| ------------ | -------------------------------------------------------------------- |
| 省略或正整数 | 默认 30 秒，单位毫秒。从创建或解除活动挂载开始计时，挂载成功取消计时 |
| false 或 0   | 第一次卸载后立即关闭，允许先创建再挂载                               |
| true         | 保留到显式关闭或进程结束                                             |

没有历史容器时，正常关闭窗口会将页面暂存到其他可用窗口。隐藏的页面仍可能播放音频。最后一个窗口关闭会释放原生实例。如果应用自行阻止进程退出，再次挂载会重新加载当前 URL，网页内存、表单和历史记录不会恢复。直接销毁窗口会跳过关闭请求钩子和迁移。进程退出后不持久化。

`page.navigate(url)` 可在首次挂载前设置地址。`reload()`、`back()`、`forward()`、`stop()` 需要已有原生实例。导航命令完成不代表加载完成。读取 `page.state`、`page.url`、`page.title`、`page.loading` 或 `page.info` 查看状态。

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
```

桌面测试启动隐藏的真实窗口和临时本地 HTTP 服务。
