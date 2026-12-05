# 栖木工作台

一个安静、本地优先的桌面效率空间：待办、快捷链接、Markdown 笔记、截图与贴图。

> 0.3.0 起桌面外壳从 Electron 迁移到 **Tauri v2**。前端 React 代码**一行未改**原样复用，只是把桌面能力那一层从 Electron 主进程换成了 Rust。迁移前后的实测对比见文末「性能对比」。

## 技术栈

| 层 | 技术 |
|---|---|
| 外壳 | Tauri 2.13（Rust 1.100，edition 2021） |
| 渲染 | WebView2 158 + React 19.3 + Vite 8.3 |
| 抓屏 | Windows Graphics Capture（`windows` crate 0.62） |
| 剪贴板 | arboard 3 |
| 图片 | image 0.25（只用来解码 PNG 送剪贴板） |

## 目录

```
src/                 前端（从 src/renderer/src 原样复制）
  bridge.ts          ← 新增：用 Tauri invoke 实现 window.workbench
  shared/api.ts      WorkbenchApi 契约（未改）
src-tauri/
  src/lib.rs         应用装配：托盘、全局快捷键、IPC 命令、自定义协议
  src/store.rs       工作区持久化（workspace.json + 每篇笔记一个 .md）
  src/external.rs    外部打开的 Markdown 文件
  src/images.rs      粘贴图片落盘与安全读取
  src/browsers.rs    浏览器探测、链接打开
  src/screenshot.rs  截图会话：浮层窗口、BMP 帧协议、复制/保存/贴图
  src/screenshot_capture.rs  WGC 抓屏（D3D11 设备复用 + 预热）
```

## 开发

```bash
pnpm install
pnpm dev:web      # 终端 A：Vite dev server（127.0.0.1:1420）
pnpm dev          # 终端 B：tauri dev
```

> `tauri dev` 会自己拉起 `beforeDevCommand`，也可以只跑 `pnpm dev`。

## 构建

推荐一条龙（会自动处理 `custom-protocol`，并产出 NSIS 安装包）：

```bash
pnpm build
```

手工两步构建也可以，但 **`--features custom-protocol` 不能省**：

```bash
pnpm build:web
cd src-tauri && cargo build --release --features custom-protocol
```

> 踩过的坑：忘了这个 feature，Tauri 会认为仍在开发期，转而连接 `devUrl`（127.0.0.1:1420），
> 打包后的应用直接白屏报 `ERR_CONNECTION_REFUSED`，而且 `strings` 也看不出异常——
> `devUrl` 本来就会作为配置内嵌进二进制。

产物：

- 可执行文件：`src-tauri/target/release/qimu-workbench.exe`，**4.3 MB**
- NSIS 安装包：`src-tauri/target/release/bundle/nsis/栖木工作台_0.3.0_x64-setup.exe`，**1.7 MB**（Electron 版 117 MB）

### 工具链要求

- Rust ≥ 1.82
- Windows 上二选一：
  - MSVC（Visual Studio Build Tools + Windows SDK）—— 官方推荐；
  - **GNU**：`rustup default stable-x86_64-pc-windows-gnu` + MinGW-w64，链接需要 `gcc`/`dlltool`/`ld`。
    本机就是这条路：`~/.cargo`（rustup）+ `~/mingw64`（winlibs 便携版，加入 PATH）。
    注意 `crate-type` 必须是 `["rlib"]`，带 `cdylib` 时 GNU ld 会撞 `export ordinal too large`。
- WebView2 Runtime（Win10 19045 一般由 Edge 自带）

本机相关配置（供重装参考）：

```toml
# ~/.cargo/config.toml
[http]
proxy = "http://127.0.0.1:7897"      # 本地 Clash
check-revoke = false

[source.crates-io]
replace-with = 'rsproxy-sparse'
[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"
```

```powershell
# rustup 发布源走清华镜像（已 setx 到用户环境变量）
RUSTUP_DIST_SERVER = https://mirrors.tuna.tsinghua.edu.cn/rustup
```

## 数据兼容

沿用 Electron 版的数据目录，**首次启动直接读到原数据**：

- 生产：`~/.qimu-workbench/`
- 开发（debug 构建）：`~/.qimu-workbench-dev/`

`workspace.json` 仍是 version 3 结构：待办/链接存元数据，每篇笔记是 `notes/*.md` 独立文件，图片在 `notes/img/<笔记名>/`。

## 截图管线（本次性能重点）

Electron 版的路径是：
`desktopCapturer.getSources`（全分辨率截图，逐屏）→ 每屏一个 BrowserWindow（各自一个渲染进程）→ 自定义协议传图。

新实现：

1. **只抓光标所在的一块屏** → 只开一个浮层窗口，不再按屏数乘上渲染进程。
2. **WGC 直接拿 GPU 纹理**：D3D11 设备 + 抓取通路在进程内**常驻复用**，启动后再后台**预热**一次，所以第一次按 F1 也不必付设备初始化成本。
3. **零编码传输**：抓到的 BGRA 前面拼 54 字节 BMP 头，直接由自定义协议 `qimu-shot://` 吐给 WebView2，解码跑在浏览器图片线程。Rust 侧不解码、不编码、不 base64。
4. 标注仍画在 canvas 上，导出时只裁剪选区，PNG 编码是唯一一次编码。

实测（1920×1080，单屏，release）：

| 场景 | 耗时 |
|---|---|
| 未预热时的首次抓屏 | ~303 ms |
| **加了启动预热后**（release，连测三次） | **66 ms / 59 ms / 65 ms** |

其中 59–66 ms 含 WGC 等一帧（约 16–33 ms）+ 显存读回 + 前端拿到图。
D3D11 设备在启动 1.2 s 后由后台线程建好，所以第一次按 F1 也走热路径。

> 对照：Electron 版按原代码注释，单屏 PNG 编码在慢机器上就要“数百毫秒”，且是多屏串行。这里没有对 Electron 版做过实测，不给出对比数字。

## 端到端验证结果

在本机（Win10 19045 / 1920×1080 / 单屏）实机跑通：

- 主界面渲染、工作区读写、笔记 Markdown 预览 ✅
- F1 截图 → 冻结帧浮层 → 框选 → 标注工具栏 → 复制到剪贴板（校验得到 560×440 图片）✅
- 钉住（贴图窗口浮于最上层）✅
- 托盘菜单、全局快捷键、单实例 ✅

## 性能对比（同一台机器、同一方法实测）

| 指标 | Electron 45 | Tauri 2.13 |
|---|---|---|
| 进程数 | 4 | 7 |
| 总 WorkingSet | 317 MB | 388 MB |
| 私有内存 | 234 MB | 284 MB |
| 主进程本身 | 97 MB | **22 MB** |
| 启动到窗口可见 | 667 ms | **85 ms** |
| 安装包 (NSIS) | 117 MB | **1.7 MB** |
| 安装后占用 | 358 MB | **~5 MB** |
| 空载 CPU | 0% | 0.2% |

**内存这一项 Tauri 没有赢。** Rust 主进程只有 22 MB（Electron 主进程 97 MB），但 WebView2 要自带一整套 Edge 浏览器进程树（browser 109 MB + GPU 70 MB + renderer 111 MB + 2 个 utility 57 MB + crashpad 8 MB），加起来比 Electron 的进程模型更重。

也就是说：**换成 Tauri 换来的是体积、启动速度和截图延迟，不是内存。**

## 已知差异与后续

1. **内存没有下降**：如需要压内存，得从数据层做（笔记列表只存摘要、正文按需加载 —— Electron 版也是这个问题）。
2. **多显示器截图退化为单屏**：只抓光标所在屏。前端仍按多屏协议工作（`session.displays` 长度为 1），扩展时在 `start_inner` 里补多屏浮层即可。
3. **Windows 上是原生标题栏**：`titleBarStyle: "Overlay"` 只在 macOS 生效。业务 CSS 的 `-webkit-app-region: drag` 在 wry 下可用（已开 `IsNonClientRegionSupportEnabled`）。
4. **`flush` 没有同步 IPC**：Tauri 无同步调用，关窗前只能 fire-and-forget。正常流程靠 380 ms 防抖自动保存 + Rust 侧关窗时 `flush_sync()` 兜底，极端情况下最后 380 ms 的编辑可能丢。
5. **前端两处 `window.close()` 在 WebView2 下是 no-op**（fatal 分支），已由 Rust 在 context 缺失时主动收窗口兜底。
6. **未做的前端优化**：笔记侧栏虚拟列表、拆分 WorkspaceProvider context。这两项在 Electron 版同样存在，属于独立的优化项，与框架无关。
