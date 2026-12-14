# 共享纹理预览测试

在仓库根目录依次执行。各个场景共用同一个测试应用和前端目录。

```powershell
npm run test:desktop -- --backend
npm run test:desktop -- --fallback
npm run test:desktop -- --texture-stream --release
```

- `--backend` 通过插件 API 验证原生与预览切换、遮挡、圆角、尺寸、隐藏、移动挂载和并行流。读取视频像素验证内容变化，模拟视频轨道结束检查强制模式报错和自动回退。
- `--fallback` 在启动测试进程时禁用 WebView2 TextureStream，验证无遮挡时仍使用原生显示、强制预览失败和默认策略回退到 JPEG。
- `--texture-stream` 用 `page.mount()` 强制纹理预览。预热阶段读取 100 个中心像素，验证红蓝交替和绿色分量变化。随后分别测量连续变色、密集文字上的移动渐变条各 5 秒和静止页面 2 秒。目标为 1920 × 1080 CSS 像素，输出的 `size` 为实际视频尺寸。`fps` 来自接收端的 `requestVideoFrameCallback`，无法直接衡量显示器呈现次数或输入延迟。
- `--benchmark` 单独测量 JPEG 路径。

`--backend` 会显示测试窗口，验证子 WebView 移动后的截图内容、动态页面帧率和反复切换时的轨道身份。原生模式通过 WebView2 CapturePreview 截图，以 15 FPS 为目标更新纹理。遮挡后停止截图，改用 Windows Graphics Capture 捕获独立的屏幕外窗口。切换时保留 WebView2 纹理流和 D3D11 设备。隐藏或卸载时释放流。

本机验证使用 Windows 11、MSVC 2022、Windows SDK 10.0.26100.0 和 WebView2 Runtime 159.0.4402.55。实验性 COM 接口声明对应 WebView2 1.0.4392-prerelease，构建无需下载预览 SDK。其他运行时或显卡可能不支持此路径。
