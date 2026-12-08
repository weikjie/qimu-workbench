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
  src/library.rs     笔记库：文件的增删改查、图片目录规则
  src/pdf.rs         PDF 导出（WebView2 PrintToPdf）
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

`workspace.json` 现在只存待办 / 快捷链接 / 链接分组（version 8）；笔记是 `notes/` 目录下的普通 `.md` 文件，图片在各自的 `{文件名}.assets/` 里。
旧的 v3 数据会自动被读取，笔记照常出现在文件列表里。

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

## 笔记 = 纯文件（0.4）

0.4 起笔记不再是「应用内实体」，而是磁盘上的普通 `.md` 文件 —— 没有内置笔记与外部文件之分：

- **侧栏**：`文件` / `大纲` 两个视图可切换，选择会持久化（`localStorage`）；
  大纲从正文里解析 `#` 标题（跳过代码块），按层级折叠，点标题跳到对应行。
- **三种编辑视图**：`默认`（所见即所得，渲染后直接改，支持 `## `、`- `、`- [ ] `、
  `` `代码` ``、`**加粗**`、`|列1|列2|` 回车等 Markdown 快捷输入和 Ctrl+1…6 标题快捷键）、
  `源码`（普通 Markdown 文本编辑）、`双栏`（源码 + 预览，滚动同步）。
- **左菜单可折叠**：顶栏左侧按钮收起/展开主导航，状态记在 `localStorage`。
- **文件列表**：笔记库目录（`~/.qimu-workbench/notes/`）下的所有 `.md`，
  以及本次会话从系统打开的任何 `.md`；按修改时间倒序。
- **列表可修剪**：右上角的移除按钮只把文件从列表里拿掉（记在 `library.json`），
  **不删磁盘上的 .md 和图片目录**；以后从笔记库文件夹再打开就会回到列表。
- **图片**：粘贴的图片存进 md 同级的 `{文件名}.assets/`，
  正文里写成 `{文件名}.assets/img-xxxx.png`；改名时目录和正文引用一起改。
- **兼容旧数据**：老笔记的 `img/<笔记名>/xxx.png` 仍然能解析，不需要手工迁移。
- **导出 PDF**：WebView2 原生 `PrintToPdf`，A4、保留背景色、嵌入中文字体子集，
  不需要装虚拟打印机。

实现上，`src-tauri/src/library.rs` 负责文件的增删改查与图片目录规则，
`src-tauri/src/pdf.rs` 负责「隐藏窗口渲染 → PrintToPdf → 落盘」，
`print.html` 是套用同一套 Markdown 排版的打印页。

## 数据层：列表只存摘要（0.3.1）

0.3.0 里笔记的**全部正文**同时存在于渲染进程的 React state 和 IPC 载荷里：
列表为了显示一句预览，要把整库文字读进内存；每次自动保存又把整库重新序列化一遍。
笔记一多，这两件事都会持续吃内存和 GC。

0.3.1 把它拆开了：

- `workspace.json` 只存 **元数据 + 预生成的纯文本摘要**，正文永远是独立的 `.md` 文件；
- 前端只拿 `NoteSummary[]`，**正文按需通过 `note_load` 读取**，同一时刻只有当前打开的那一篇在内存里；
- 保存分成两条通道：`workspace_save` 只写元数据（几百 KB），`note_save` 只写真正改动的那一篇；
- 启动**只读 `workspace.json`**，不再把每篇正文读一遍；
- 摘要由主进程生成（规则与原来的前端 `getExcerpt` 一致），升级时自动重建。

### 实测（500 篇笔记 / 8.74 MB 正文，同一台机器）

| 指标 | 0.3.0 | 0.3.1 |
|---|---|---|
| 渲染进程 JS 堆 | 19.97 MB | **3.27 MB** |
| 总 WorkingSet | 428.9 MB | **367.8 MB** |
| 私有内存 | 354.5 MB | **298.6 MB** |
| Rust 主进程 | 52 MB | 44.1 MB |

只有 2 篇笔记时总占用是 361 MB，和 500 篇时的 367.8 MB 基本持平，
说明**内存不再随笔记库大小增长**（改造前从 2 篇到 500 篇要多占约 41 MB）。

> 这省下来的是「数据随规模增长」的那部分，不是 WebView2 的 ~350 MB 基线。
> 低配机上真正的大头仍然是浏览器内核本身。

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

1. **内存基线没变**：数据层已经不再随笔记量增长（见上一节），但 WebView2 本身的 ~350 MB 基线还在，这一层换不掉。
2. **文件列表没有搜索框**：改成文件模型后暂时只有列表，文件名过滤/全文搜索都还没做。
3. **多显示器截图退化为单屏**：只抓光标所在屏。前端仍按多屏协议工作（`session.displays` 长度为 1），扩展时在 `start_inner` 里补多屏浮层即可。
4. **Windows 上是原生标题栏**：`titleBarStyle: "Overlay"` 只在 macOS 生效。业务 CSS 的 `-webkit-app-region: drag` 在 wry 下可用（已开 `IsNonClientRegionSupportEnabled`）。
5. **`flush` 没有同步 IPC**：Tauri 无同步调用，关窗前只能 fire-and-forget。正常流程靠 380 ms 防抖自动保存 + Rust 侧关窗时 `flush_sync()` 兜底，极端情况下最后 380 ms 的编辑可能丢。
6. **前端两处 `window.close()` 在 WebView2 下是 no-op**（fatal 分支），已由 Rust 在 context 缺失时主动收窗口兜底。
7. **未做的前端优化**：笔记侧栏虚拟列表、拆分 WorkspaceProvider context。这两项在 Electron 版同样存在，属于独立的优化项，与框架无关。
