# 阶段 1：拖放和剪贴板验证

**验收结论：阶段 1 暂不通过。** 旧版 intake 的 Linux、Windows 部分用例及 macOS 实测已有记录。修复版已于 2026-11-15 在真实 arm64 Mac 原生构建并完成本轮 GUI 回归：HTML5 五类本地拖入拿到准确路径，JPEG／RAW 复制各自补测通过；旧候选关窗崩溃已修复；Chrome 16 项图片复制及 Safari 三格式网页拖入／显式 URL 读取通过。两项地址复制仍返回 busy，Finder 完整批次仍有驱动／导出覆盖缺口。下文列出的 Windows 与其他平台剩余用例仍待补。

**进度更新（2026-12-20）：**用户允许在补测完成前继续[任务 10 开发](spike/history/TASK10.md)。下文“禁止开始”是当时的排期限制，不再限制分支开发；并未补齐阶段 1 真机验收或确定 macOS 浏览器拖入方案。`13818add` 的[三端探针构建](https://github.com/tursom/RapidRAW/actions/runs/50572202778)已通过并核对产物，不能当作正式应用构建或输入实测。任务 1 的 Windows 性能记录见 [BASELINE.md](BASELINE.md)，macOS、移动硬盘等缺项仍待补。

macOS 的旧版实测、修复版进度及待验矩阵见 [macOS 记录](spike/intake/evidence/macos/README.md)。[旧版摘要与原始记录哈希](spike/intake/evidence/macos/observations.json)明确绑定旧客户端提交；本轮源码、构建与有边界的运行结果另见 [修复版实测索引](spike/intake/evidence/macos/runtime-validation.json)，两者不能混用。主机地址只是临时运行参数，不写入产品配置。

**任务 7 本轮补齐：**新增 Mac 原始 PNG/changeCount 时序探针和报告完整性诊断，纳入客户端打包与协议测试；具体改动和本轮检查见文末“任务 7 验证工具补齐”。这些工具改动不改变上述真机验收结论。

范围对应 `rapidraw-handoff/PLAN.md` 第 7 节阶段 1、`TASKS.md` 任务 7。基于 `92a70324`，最初在 `spike/phase-1-image-intake` 分支实施。用户后续明确要求将提交 rebase 到 `main` 并推送，此交付决定取代最初“验证代码不合入主线”的安排。改动仅包括本报告和 `spike/intake/`，验证工具保持独立；正式编辑器、Android、图片导入及编辑记录均没有改动。

## 实验工具

`spike/intake/` 是独立的 Tauri 小应用，不编译 RapidRAW 的 RAW/GPU 管线。Tauri 固定 2.12.1，独立 `Cargo.lock` 以正式应用锁文件为种子生成，Tauri/Wry/tao 及相关运行库版本与基线一致；npm CLI 同样固定 2.12.1。图标复用仓库的 `src-tauri/icons/`，因此应保留完整仓库目录运行。真机复测时保留这些锁文件，避免版本漂移影响结论。

- `web/index.html`、`probe.js`、`style.css`：测试页面、事件记录和图片 File 解码。
- `src-tauri/tauri.conf.json`：原生拖放开启；`tauri.html5.conf.json`：关闭原生拖放的对照配置。
- `src-tauri/src/main.rs`：环境信息、后台剪贴板命令和 JSON 报告保存。
- `src-tauri/src/lib.rs`：系统剪贴板格式枚举、文件/图片/文本读取及分段计时。
- `src-tauri/src/additional_objects.rs`：Windows WebView2 的可选原生路径接收探针；勾选复选框后通过异步命令注册，COM 对象只在 UI 线程使用。
- `src-tauri/src/macos_drag.rs`、`drop_capture.rs`：Mac HTML5 实例限定的拖放观察和显式单次采集关联；只包装应用自己的精确 Wry 类方法，未追踪实例透传，不改系统类、对象 isa 或 KVO，不按文件名推测路径。
- `src-tauri/src/clipboard_read.rs`：文件优先、完整重读、单请求许可及可终止的 self-worker；原生阻塞调用的总期限由父进程监督。
- `src-tauri/src/original_image.rs`：显式来源 URL 请求，检查真实图片格式、大小和像素上限，保留响应原字节摘要，不重新编码。
- `src-tauri/examples/clipboard.rs`：无需 WebView 的剪贴板命令行探针。
- `src-tauri/examples/clipboard_macos_timing.rs`：Mac 专用原始 PNG 直读/changeCount 时序探针；在首次内容读取前不枚举格式、不读取文件或文本，解码和摘要延后到观察结束，独立操作见 [MACOS-TIMING.md](spike/intake/MACOS-TIMING.md)。
- 其余配置及锁文件仅用于独立构建；正式应用的配置、依赖和标识符未修改。

原生拖放记录 `enter / over / leave / drop`，包括 Tauri 提供的路径。HTML5 同步保存 `DataTransfer.types / items / files`、目录标记、非标准 `File.path` 是否存在，以及 URI/HTML/文本摘要，异步结果保留同一 `htmlDropId`。Mac 中已取得原生路径时不读取本地 File 字节；无法关联时保留 unresolved。网页 File 按实际签名和字节摘要记录。默认不请求 URL，只有点击“读取原始图片 URL”才请求唯一的 HTTP(S) 来源候选；这是一次新请求，不冒充原始拖放字节。字符串摘要最多保留 4096 个字符。

系统剪贴板只在点击按钮时读取，GUI 使用受监督的 worker。非空文件列表优先返回，跳过可能只是图标或缩略图的图片表示；图片仍有三种诊断模式：`compare` 测两条路径，`prefer-png` 优先原始 PNG，`reencode` 测解码重编码。原始 PNG 的格式名为 Windows `PNG`、macOS `public.png`、Linux `image/png`，直接调用 `get_buffer`，不以格式枚举结果为条件。签名和完整解码均通过后才算有效 PNG；分别记录读取、解码、像素及字节摘要耗时。对照模式总耗时不能当作 PNG 优先模式耗时。

文本摘要最多保留 512 个字符。GUI 按钮和后端许可共同限制并发，父进程可终止并回收阻塞的读取进程。焦点保护和重试阈值仍待 Mac 验证。顺序格式读取不是原子快照，count 在读取期间变化会使该轮失效；稳定 count、空列表或两次相同旧标记也不证明本次复制已经发布。持续无可靠结果保留 busy/unresolved，不据此粘贴调整参数。库错误原样记录；Linux X11 的成功空列表／空字符串同样不能当作该格式存在。

## 在 Windows/macOS 上运行

先安装 [Tauri 桌面构建前置依赖](https://v2.tauri.app/start/prerequisites/)、Rust、Node.js。Windows 需要 WebView2 和 MSVC 构建工具，macOS 需要 Xcode Command Line Tools。独立工具不要求先构建 RapidRAW。

在仓库根目录执行：

```sh
cd spike/intake
npm ci
npm run native
```

关闭窗口并结束前一次进程后，在同一目录运行对照模式：

```sh
npm run html5
```

启动后确认环境行中的 `nativeDragDrop`：前者为 `true`，后者为 `false`。记录系统版本、WebView2/macOS 版本、来源浏览器版本、用例和素材尺寸。**每个模式分别启动、分别导出记录。** macOS 上接收端始终是 WKWebView，Safari/Chrome 指拖入或复制图片的来源浏览器；Windows 上接收端是 WebView2。

仅测试剪贴板可在 `spike/intake/src-tauri/` 执行：

```sh
cargo run --locked --no-default-features --example clipboard
```

release 下单独测 PNG 优先或旧路径：

```sh
cargo run --locked --release --no-default-features --example clipboard -- prefer-png
cargo run --locked --release --no-default-features --example clipboard -- reencode
```

CLI 的 `totalMs` 是原生诊断总耗时，不含 WebView 往返、导入写盘或正式解码管线。`rawPng.value.readMs` 只计原始字节读取，完整 PNG 验证和摘要计算另计。

点击“导出 JSON”后，Tauri 会将报告写入这个独立工具的应用数据目录 `results/`，界面记录 `report-saved.path` 的完整路径。默认位置为：

- Windows：`%APPDATA%/io.github.tursom.rapidraw.intake-spike/results/`
- macOS：`~/Library/Application Support/io.github.tursom.rapidraw.intake-spike/results/`

报告包含环境、时间、每条记录的人工来源标签、实际数据或错误，以及耗时。普通浏览器打开测试页只能检查 HTML5 部分，导出采用浏览器下载；这不构成 Tauri 实测。

## 真机操作和记录方法

1. 先用默认原生模式，从资源管理器/访达拖单图、多图、文件夹、混合选择、中文/日文文件名、RAW 和 JPEG。核对 `native-drop.paths` 是否完整。此探针只观察，不实现格式过滤或文件夹拒绝。
2. 从每个来源浏览器拖网页 JPEG、PNG、WebP，以及一个大尺寸图片；至少包含一个真实网站的 WebP，记录来源 URL、实际 MIME、尺寸和浏览器版本。记录收到的是路径、图片 File、URL/HTML，还是完全没有事件；不要用“存在 drop 事件”代替“图片数据可用”。
3. 在 HTML5 模式重复上述本地及浏览器操作。分别检查绝对路径是否可用、图片 File 能否解码。本地 File 只有文件名或字节不代表已有正式 RAW 打开的本地路径方案。
4. 逐一测试资源管理器/访达“复制”、浏览器“复制图像”、浏览器“复制图像地址”、系统截图、纯文本、空剪贴板，以及文本 `RapidRAW:adjustments`。每次复制后点击“读取系统剪贴板”，核对原生格式、文件列表、图片和文本四项结果。
5. 浏览器复制图片至少用一张小图和一张大图（例如 6000×4000 或更大，记录实际尺寸），各重复 3 次。记录 `image.value.readMs`、`image.value.png.elapsedMs`、`image.value.png.value.bytes`、`totalMs` 和 `roundTripMs`；`image.elapsedMs` 包含 PNG 编码，不应当作单纯读取耗时。单独记录首次与后续读取。
6. 在来源/用例输入框内粘贴普通文本，确认页面未拦截。聚焦虚线测试区域后粘贴会额外记录 HTML paste，但系统剪贴板结论以 Rust 按钮的结果为准。
7. 每个平台每种模式导出 JSON，把下表“未测”替换为事件类型、数据可用性、耗时及报告文件名。未收到事件时，在“用例/素材”补写“未收到事件”并点击“记录当前用例/观察”，保留人工观察。报告还会保存导出时的当前来源标签；无事件不能凭空生成成功记录。

## 目标平台实测矩阵

Windows 已在 `pc.lan` 的实际桌面会话测试，来源页面由该机本地 HTTP 服务提供，图片是生成素材；没有将 Linux、合成 DOM 事件或无效鼠标落点填作目标平台成功。以下 Mac 行来自旧客户端 `ab016af8` 的真实桌面验证，原始内容私下保留，摘要与哈希见 macOS 记录；不能移用为本次修复的通过结论。

| 系统    | 来源                                               | 原生模式拖入                    | HTML5 模式拖入                                            | 复制图片/文件后系统读取                                 | 大图耗时/报告                               |
| ------- | -------------------------------------------------- | ------------------------------- | --------------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------- |
| Windows | Edge：网页 JPEG、小图/大图（PNG/WebP 拖放待补）    | 真实源端拖动，目标未收到事件    | 图片 File 字节可用、可解码；无物理路径                    | JPEG、PNG、WebP 复制已测；大图即时读取有占用风险        | debug 历史记录及 release CLI 补测见后文     |
| Windows | Chrome：网页 JPEG、小图/大图（PNG/WebP 拖放待补）  | 真实源端拖动，目标未收到事件    | 图片 File 字节可用、可解码；无物理路径                    | JPEG、PNG、WebP 复制已测；大图即时读取有占用风险        | debug 历史记录及 release CLI/窗口补测见后文 |
| Windows | 资源管理器：单图/多图/文件夹/混合                  | 自动化落点/焦点无效，待有效复验 | 自动化落点/焦点无效，待有效复验                           | CF_HDROP 原生格式生成/读取已验证；不是资源管理器 Ctrl+C | 不适用                                      |
| Windows | Windows Shell 原生 OLE 来源：文件/目录/混合/中日文 | 真实 native-drop 路径全部匹配   | 真实 HTML drop、目录标记及 AdditionalObjects 路径全部匹配 | 不涉及剪贴板                                            | 原始记录已保存                              |
| macOS   | Safari：网页 JPEG/PNG/WebP                         | 收到事件但路径为空              | File 可解码，无路径；WebP 变为 PNG                        | 18 项及两份导出通过，全部走 TIFF 后备                   | 首次直读时序另见 Mac 记录                   |
| macOS   | Chrome：网页 JPEG/PNG/WebP，含真实网站 WebP        | 收到事件但路径为空              | File 可解码，无路径                                       | Native/HTML5 各九项及导出通过；不是连续单次 18 项       | 直接 PNG 首读有 nil，三秒总期限未验证       |
| macOS   | 访达：单图/多图/真实 RAW/目录/混合                 | 五项拖入完整路径通过            | 五项收到 File/目录元数据，但路径全为空                    | 两个模式各两项文件复制路径通过；附带图像表示不稳定      | 14 项完整执行，九项路径通过、五项路径缺口   |

| 系统剪贴板其他来源                                 | Windows                                     | macOS                                                               |
| -------------------------------------------------- | ------------------------------------------- | ------------------------------------------------------------------- |
| 系统截图                                           | 未测                                        | 两模式 1080×220，RGBA 一致；两份导出                                |
| 浏览器“复制图像地址”（Edge/Chrome；Safari/Chrome） | 未测                                        | Safari/Chrome 均已核对                                              |
| 普通文本、空剪贴板、调整参数标记                   | Win32 生成内容，实际 Rust 读取已测          | 六项及两份导出通过；空内容为 AppKit 清空控制                        |
| 大图首次及后续读取各 3 次                          | Chrome/Edge 各 3 次已测；不是干净进程冷启动 | 12 次独立首读中十次 nil；36 次迟后参考完整；不是新 Rust worker 验证 |

## 源码/文档结论与方案选择

**已选定实验剪贴板依赖：`clipboard-rs = "=0.3.5"`。** 它直接提供 `available_formats()`、`get_files()`、`get_image()`、`get_text()` 和 PNG 转换，可在一个依赖里完成本阶段要求的原生格式诊断和计时。上下文在同一个后台任务内创建和使用；界面在任务完成前禁用读取按钮，避免重复操作竞争 Windows 剪贴板。无需 watcher。

曾核对 `arboard 3.7.0`（以及 3.6.1）提供 `Clipboard::get().file_list()`。用户已在更新后的 PLAN.md 第 6.4 节将正式依赖定为 `clipboard-rs = "=0.3.5"`，Windows 再直接依赖同版本 `clipboard-win`，不再将 arboard 列为待选方案。本轮占用实验的 Windows 直接依赖为 `clipboard-win = "=5.4.3"`，与既有传递依赖版本相同。

**Windows 选定 HTML5 图片字节加 AdditionalObjects 本地路径；macOS 的 HTML5 加实例限定观察器候选已完成部分真机验证，整体尚未验收。** Windows 实测原生模式收不到 Chrome/Edge 的网页 JPEG 拖入；HTML5 模式两者均成功。Windows Shell 提供的原生文件/目录/混合拖放在 HTML5 模式也已取回正确的物理路径。Mac 新候选的五类本地拖入已取得正确根路径；桥接采用单次明确准备的双侧关联，不能靠最近一次事件猜路径。网页字节、显式 URL 与剩余生命周期范围分别验收。本次只修独立验证工具，不修改正式应用的拖放配置。

Windows 的 `chrome.webview.postMessageWithAdditionalObjects` 能将 File 送到原生端的 `ICoreWebView2File::Path`；Tauri/Wry 的普通字符串 IPC 不会把 AdditionalObjects 自动转为路径。需要通过 `with_webview` 注册 Windows COM 接收器，并在 WebView2 UI/STA 线程读取属性。macOS 没有这个接口，需要另外验证 WKWebView 的行为。

工具中的 AdditionalObjects 复选框现已连接 Windows 原生接收器。只有 `additional-paths` 的 `phase=receive, ok=true` 及实际 `paths` 才证明路径可用；发送成功或注册成功均不足以证明接收。实测：通过 CDP 文件输入提供的两个磁盘 File 可回传完整路径，含中日文文件名；Chrome/Edge 拖来的网页图片调用该 API 报“不是磁盘文件”，但它们的 HTML5 图片字节可解码。文件输入路径验证不替代资源管理器的实际拖放验证。

接收器新增的直接依赖 `windows=0.62.2`、`webview2-com=0.39.1` 都与现有 Wry 栈的锁定版本一致，且仅在这个独立实验的 Windows desktop 特性启用。注册入口必须是异步命令；同步安装曾导致 WebView 无响应。发送消息使用 JSON 字符串：对象消息会使现有 Wry 字符串 IPC handler 提前失败，接收不到附加路径；改成字符串后已验证路径回传和后续正常 IPC。

本探针嵌入静态页面，接收器只接受 `http://tauri.localhost` origin。正式程序的 Vite 开发入口需要同步匹配受信 origin，不能直接沿用这个固定值到开发服务器，也不能放开任意来源。

尚不能断言“浏览器拖入代价过大”，也未决定第一版只支持粘贴。若后续实测得到这个结论，按 PLAN.md 第 11 节向产品负责人报告后决定。本地拖入优先的产品规则保持有效。

证据链接（源码/文档检查，不是本工具的真机结果）：

- [Tauri dragDropEnabled 配置](https://v2.tauri.app/reference/config/#windowconfig)
- [clipboard-rs 0.3.5 公共 API](https://docs.rs/clipboard-rs/0.3.5/clipboard_rs/trait.Clipboard.html)、[RustImage](https://docs.rs/clipboard-rs/0.3.5/clipboard_rs/common/trait.RustImage.html)
- [arboard 3.7.0 Get::file_list](https://docs.rs/arboard/3.7.0/arboard/struct.Get.html#method.file_list)
- [WebView2 JavaScript 接口](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/javascript/webview)、[ICoreWebView2File](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2file)、[线程模型](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/threading-model)
- [Tauri with_webview](https://docs.rs/tauri/2.12.1/tauri/webview/struct.WebviewWindow.html#method.with_webview)、[Wry 0.57.0 Windows IPC 源码](https://docs.rs/crate/wry/0.57.0/source/src/webview2/mod.rs)

## 本机实际检查

环境：Linux x86_64；Rust 1.99.1、Node 26.12.1。首次检查时没有 DISPLAY/Wayland 会话及 GTK3/WebKitGTK 开发库；2026-11-06 补装 GTK 3.24.52、WebKitGTK 2.54.2、Xvfb、xclip 和 xdotool 后，已完成下述独立窗口构建及 X11 虚拟显示会话实测。最终实验锁文件为 Tauri 2.12.1、tauri-runtime-wry 2.12.1、Wry 0.57.0、tao 0.37.1、clipboard-rs 0.3.5；CLI 固定 2.12.1。正式应用锁文件保持原样。初次 `tauri info` 检查使用了自动解析的较新补丁版本，提交前已固定并核对上述基线版本。

| 命令/用例                                                                            | 实际结果                                                                                                                                              |
| ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cd spike/intake && npm install --ignore-scripts`，随后 `npm ci --ignore-scripts`    | 成功，生成并验证独立 npm 锁文件；没有新增正式应用依赖                                                                                                 |
| `cd spike/intake && npm run check`                                                   | 成功，验证页面 JavaScript 语法                                                                                                                        |
| `cd spike/intake/src-tauri && cargo check --locked --no-default-features --lib`      | 成功；仅验证剪贴板测量核心，不包含 Tauri 窗口及命令接线                                                                                               |
| 同目录 `cargo clippy --locked --no-default-features --lib --examples -- -D warnings` | 成功                                                                                                                                                  |
| 同目录 `cargo run --locked --no-default-features --example clipboard`                | 正常返回 `contextError: $DISPLAY variable not set and no value was provided explicitly`，无 panic。只验证无图形环境的错误报告路径，不是读取剪贴板成功 |
| 同目录 `cargo fmt -- --check`                                                        | 成功                                                                                                                                                  |
| 同目录 `cargo check --locked`                                                        | 首次因缺少 `gdk-3.0` 失败；2026-11-06 补库后完整 desktop 检查通过，见下文                                                                             |
| `cd spike/intake && npm exec tauri -- info`                                          | 首次识别独立应用配置和依赖，报告缺少 WebKitGTK 和 rustup；补库后的可选重查因 crates.io 连接重置而超时，未作为构建结论依据                             |
| 两种合并后配置的 JSON Schema 检查，共享图标存在检查                                  | 通过。使用官方 Tauri 2 schema 和 Ajv，关闭 schema 中非标准数字格式注解的校验；结构、属性和类型校验开启                                                |
| Linux headless Chromium 158.0.8127.18，Playwright 合成 DataTransfer                  | PNG File 元数据及 32×32 图片解码、URI/HTML 摘要、输入框粘贴未被拦截、JSON 下载、清空记录通过                                                          |
| 同一浏览器，模拟 `window.__TAURI__` 桥接                                             | 原生事件转录、剪贴板命令及往返耗时记录、报告保存调用、AdditionalObjects 缺失报错、剪贴板错误后按钮恢复通过。是 mock，不是原生集成测试                 |
| 仓库根目录 `npm ci --ignore-scripts`、`npm run build`                                | 成功；生产前端构建通过，有既有大包体积提示                                                                                                            |
| `cd src-tauri && cargo fmt -p RapidRAW -- --check`                                   | 成功                                                                                                                                                  |
| 仓库根目录 `npm run typecheck`                                                       | 失败：64 处既有 TS 错误，例如 CopyPasteSettingsModal、CullingModal、MasksPanel；未修改这些源文件                                                      |
| 仓库根目录 `npm run lint`                                                            | 失败：835 个错误、45 个警告，位于既有源文件；未修复范围外问题                                                                                         |
| 仓库根目录 `npm run i18n:check`                                                      | 失败：既有语言文件格式/顺序差异，uk 缺少两个 hideCollapsedPanels 键；dry-run 未改写文件                                                               |
| 仓库根目录 `npm run format:check`                                                    | 失败：既有 436 个文件不符合格式；仅格式化本次新增文件                                                                                                 |

浏览器冒烟使用本机已安装的 Playwright 和 Chromium，通过临时 Node HTTP 服务加载实验页面。拖放由合成 `DataTransfer`/`DragEvent` 触发；模拟 Tauri API 返回固定响应并核对事件、错误分支及导出的 JSON。临时脚本为 `/tmp/tbt-intake-smoke.cjs`。这些检查只证明页面记录逻辑可执行，不证明跨应用拖放、系统剪贴板、WebView2/WKWebView 或目标平台下载行为。

### Linux 完整构建及实际窗口复验（2026-11-06）

安装执行 `pacman -S --needed --noconfirm gtk3 webkit2gtk-4.1 xorg-server-xvfb xclip`，另装 `xdotool`。首次下载因镜像旧版本 404，整笔事务未安装；随后从 `archive.archlinux.org/packages/<首字母>/<包名>/` 补齐缺失精确版本包及 `.sig` 到 pacman 缓存，再重跑成功。没有执行系统更新、修改镜像配置或关闭签名校验。安装日志为 `/tmp/tbt-spike-pacman.log`、`/tmp/tbt-spike-archive.log` 和 `/tmp/tbt-spike-xdotool-install.log`。

| 命令（独立应用目录内）                                                                 | 实际结果                                                            |
| -------------------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| `src-tauri/`: `cargo check --locked`                                                   | 通过；默认特性包含 `desktop`，检查真实 Tauri 窗口、命令和剪贴板核心 |
| `src-tauri/`: `cargo build --locked`                                                   | 通过；完整 debug 可执行文件成功链接，随后实际启动                   |
| `src-tauri/`: `cargo clippy --locked --all-targets -- -D warnings`                     | 通过；包含 desktop、库和 example                                    |
| `npm exec tauri -- build --debug --no-bundle --config src-tauri/tauri.html5.conf.json` | 通过；HTML5 对照配置实际构建及启动，`nativeDragDrop=false`          |
| `npm run check`、`src-tauri/`: `cargo fmt -- --check`                                  | 通过                                                                |

没有发现需要修复的实验代码编译问题。Tauri CLI 自动添加的两个空 `features` 数组已恢复，应用代码、依赖和锁文件均未改动。对照运行后重新执行默认配置的 check/build/Clippy，全部通过；最终构建产物恢复为原生模式。这里验证的是 debug 应用，没有执行 release 优化构建或安装包打包。

使用 `xvfb-run ... dbus-run-session -- .../target/debug/rapidraw-intake-spike` 启动真实 GTK 窗口。初次 Xvfb 在本机 NVIDIA EGL 路径崩溃，继而导致 GTK 初始化失败；本次测试进程采用以下软件渲染设置后成功，未修改全局驱动配置：

```sh
LIBGL_ALWAYS_SOFTWARE=1 \
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json \
xvfb-run -a -s '-screen 0 1280x1024x24 -extension GLX' \
dbus-run-session -- ./src-tauri/target/debug/rapidraw-intake-spike
```

自动化通过 WebKitGTK 已有的 `WEBKIT_INSPECTOR_HTTP_SERVER=127.0.0.1:19231` 连接本机调试窗口，点击实际页面按钮并检查 DOM/原生导出文件；没有 mock `window.__TAURI__` 或增加应用测试钩子。测试时 `XDG_DATA_HOME=/tmp/tbt-spike-linux-data`，报告由实际 `save_report` 命令写到该目录下的应用 `results/`。软件渲染和缺少 AT-SPI 服务有警告，未阻止窗口和 IPC 运行。截图及完整日志保存在 `/tmp`；结束后关闭本次窗口、来源程序、调试端口和 Xvfb/dbus 会话。

| 用例及来源                                           | 实际结果                                                                                                                                                                 |
| ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 两种实际 Tauri 窗口初始化                            | `environment` 原生 IPC 返回 `os=linux`，原生/HTML5 模式的 `nativeDragDrop` 分别为 `true/false`；事件监听和剪贴板按钮正常启用                                             |
| xclip：中日文普通文本、`RapidRAW:adjustments`        | 实际 X11 选择区读取成功，文本摘要及标记匹配；不是 JS mock                                                                                                                |
| xclip：含空格、中文文件名的 `text/uri-list`          | `files.value` 保留百分号编码的 `file:///...` URI；此 Linux 库结果尚不是已解码的本地路径                                                                                  |
| xclip：32×32、6000×4000 生成 PNG，各连续读取 3 次    | 原生图片读取、尺寸、PNG 编码及往返计时成功；详见下表                                                                                                                     |
| xclip：无剪贴板 owner                                | 格式枚举返回 X11 Atom 错误，图片返回 `No image data found`；文件返回成功空列表、文本返回成功空字符串，页面按钮恢复可用                                                   |
| xdotool：实际 Ctrl+V                                 | 普通输入框收到文本；聚焦测试区域后记录真实 `html-paste`，文本内容匹配                                                                                                    |
| 临时 GTK 来源窗口：实际 Xdnd，原生模式               | 收到 `native-enter/over/drop/leave`；混合 PNG、中文空格文件名、目录、占位 `.RAW` 文件的四条绝对路径完整。没有执行 RAW 解码或文件过滤                                     |
| 同一 GTK 来源：实际 Xdnd，HTML5 模式                 | 收到 `html-enter/drop`，但 `files=[]`、URI 字符串为空，仅 HTML 锚点包含第一条 file URI；没有可解码图片数据或目录标记。仅代表此 GTK URI 来源，不推断文件管理器/浏览器表现 |
| 两种实际 WebView：合成 DOM `DataTransfer` / PNG File | 32×32 图片 File 元数据及解码成功，`File.path=null`；原生模式另验证 URI/HTML 摘要。这一行是合成事件，不是跨应用文件字节传输成功                                           |
| 两种模式“导出 JSON”                                  | 实际 Rust `save_report` 写文件成功，回读确认模式、事件及剪贴板数据，原始报告见下文                                                                                       |

6000×4000 素材是生成的灰度梯度转 RGB PNG，输入 81,157 字节；32×32 素材为生成的纯色 PNG。以下是最终测试序列的三次读取，进程和库已经经过前面的排查读测，**第 1 次不是进程冷启动**。这是 Linux X11、软件渲染、debug 构建、xclip 来源的结果，不能当作 Windows/macOS 浏览器复制图片的性能：

| PNG 尺寸 / 次数 | 图片读取 `readMs` | PNG 编码 ms | 编码字节数 | 原生 `totalMs` | 页面往返 ms |
| --------------- | ----------------- | ----------- | ---------- | -------------- | ----------- |
| 32×32 / 1       | 50.37             | 0.19        | 221        | 201.66         | 203         |
| 32×32 / 2       | 50.45             | 0.26        | 221        | 202.01         | 203         |
| 32×32 / 3       | 51.57             | 0.19        | 221        | 153.27         | 154         |
| 6000×4000 / 1   | 574.98            | 2779.72     | 473244     | 3510.01        | 3512        |
| 6000×4000 / 2   | 586.03            | 2752.90     | 473244     | 3492.54        | 3493        |
| 6000×4000 / 3   | 594.30            | 2774.40     | 473244     | 3523.97        | 3525        |

读取耗时包含系统图片读取和解码，PNG 编码另外计时；总耗时还含格式枚举、文件、文本的顺序探测。报告原样保留不支持格式返回的空值和具体错误，不能把图片格式之外的 `text.ok=true` 解释为剪贴板同时存在文本。

可复核产物：

- [原生模式原始 JSON](spike/intake/evidence/linux-x11/native.json)：原生 IPC、X11 剪贴板、实际键盘粘贴、实际 Xdnd 路径，以及明确标注的合成 HTML5 事件。
- [HTML5 模式原始 JSON](spike/intake/evidence/linux-x11/html5.json)：真实 GTK URI 拖入未获得 File 的结果、人工观察、合成 File 解码、原生剪贴板 IPC。
- `/tmp/tbt-spike-linux-{check,build,clippy}.log` 和 `/tmp/tbt-spike-linux-final-{check,build,clippy}.log`；`/tmp/tbt-spike-linux-html5-build.log`；`/tmp/tbt-spike-linux-{js-check,fmt,versions}.log`。
- `/tmp/tbt-spike-linux-smoke.log`、`/tmp/tbt-spike-html5-smoke.log`，以及 `/tmp/tbt-spike-linux-artifacts/` 内的截图、素材和计时汇总。初期断言按实际库的空值语义修正，失败记录保留在 `*-attempt*.log`，最终两套脚本退出码均为 0。
- 临时驱动 `/tmp/tbt-spike-inspector.py`、`/tmp/tbt-spike-linux-smoke.py`、`/tmp/tbt-spike-html5-smoke.py`；实际拖放来源 `/tmp/tbt-spike-xdnd-source.c`。原生窗口日志 `/tmp/tbt-spike-linux-native-window.log`，HTML5 窗口日志 `/tmp/tbt-spike-linux-html5-window.log`，最初 Xvfb 崩溃栈 `/tmp/tbt-spike-xvfb-diagnostic.log`。

## Windows 实机复验（2026-11-06）

主机 `pc.lan`，Windows 10 x64、内核版本 `10.0.19045`。现有 Rust/Cargo 1.99.1、Visual Studio 2022 C++ 工具、Node 22.23.2；来源 Chrome `156.0.8078.74`、Edge `156.0.4314.58`，接收端 WebView2 `156.0.4314.58`。源码按用户指定用 rclone 放到 `E:\projects\tbt\rapidraw-intake-spike`，复用现有 Rust，没有运行此前准备的 Rust 安装脚本。

编译和 UI 驱动通过临时计划任务在已登录的 **Session 1** 执行，`UserInteractive=true`，没有将 SSH Session 0 的剪贴板当作桌面剪贴板。浏览器使用这个目录下的独立 profile，没有接入用户已打开的浏览器标签页。CDP 仅设置实验标签、读取日志、提供明确标注的文件输入及调试信息；浏览器拖放使用实际 Win32 鼠标事件，复制图片通过真实浏览器右键菜单选择。

Windows Cargo 公网下载持续超时，改由 Linux `cargo fetch --locked --target x86_64-pc-windows-msvc` 准备锁定依赖，通过内网传到项目专用 `cargo-home/`，使用 `--offline` 构建。Python 自动化依赖同样通过独立 `venv/` 离线安装。没有修改全局 PATH 或 Cargo 配置。以下命令均以独立工具的 `src-tauri/` 为工作目录：

| 实际命令                                                                   | 结果                                                      |
| -------------------------------------------------------------------------- | --------------------------------------------------------- |
| `cargo build --locked --offline`                                           | 原生模式编译及运行成功                                    |
| 设置 `TAURI_CONFIG` 为 `tauri.html5.conf.json` 内容，再执行同一 build 命令 | HTML5 对照编译及运行成功，页面确认 `nativeDragDrop=false` |
| `cargo build --locked --offline --no-default-features --example clipboard` | 剪贴板 CLI 编译及桌面会话运行成功                         |
| `cargo clippy --locked --offline --all-targets -- -D warnings`             | 通过，包含 Windows COM 接收代码                           |

可直接运行的两个 debug 可执行文件保留在 `E:\projects\tbt\rapidraw-intake-spike\artifacts\intake-native.exe` 和 `intake-html5.exe`，命令行探针为同目录 `clipboard.exe`。源码、构建日志、临时 UI 驱动和所有尝试的原始 JSON 均保留在该项目目录，源码和图片来源目录没有混放。

测试结束后已移除两个临时计划任务并关闭本次应用及专用浏览器进程，回读确认剩余数量均为 0；恢复并核对生成的大小图素材仍在。用户原有浏览器进程、Rust、全局配置和项目目录保留。

### 浏览器拖放与路径接收

- 来源是 `http://127.0.0.1:8765/source.html`，图片为生成 JPEG：小图 1024×768、14,735 字节；大图 6000×4000、23,288,788 字节。大图使用固定随机种子的高熵 RGB 像素。此次不泛化为所有远程网站、CDN、受保护图片或 PNG 来源均已通过。
- 最终浏览器拖放记录同时核对来源 `dragstart.isTrusted=true`、目标落点所属窗口以及 `dragend.dropEffect`。原生模式两浏览器均无目标拖放事件，源端结束为 `none`；HTML5 模式均为 `copy`，收到 `image/jpeg` File、URI/HTML/文本，图片能解码到原始尺寸。大图解码约 40 ms。`File.path=null`，不能从文件名推断源路径。
- 勾选 AdditionalObjects 后，原生注册确认成功。通过 CDP 文件输入提供两个磁盘 File 后，真实 COM 接收器回传完整绝对路径，包含中日文；这一步没有伪装为资源管理器的物理拖动。
- 同一接收器面对 Chrome/Edge 实际拖入的网页图片，JS API 报 `additional File object is not a file on the disk`，图片的 File 字节仍可解码。正式实现应分别处理磁盘路径和网页字节，不应对网页 File 强求物理路径。
- 路径回传后再次调用 `environment` 并导出报告成功，现有 Tauri IPC 保持可用。首次同步安装导致无响应、对象消息发送后无路径回调的失败尝试保留在 Windows 项目的原始记录里；最终代码分别用异步安装和 JSON 字符串发送解决，并重跑验证。

本地路径另用真实 Windows Shell 数据对象完成了端到端验证。最小来源窗口调用 Shell `GetUIObjectOf` 取得磁盘对象的 `IDataObject`，通过原生 OLE `DoDragDrop`、实际鼠标移动及释放拖入 Tauri；没有合成 DOM 拖放事件。它与资源管理器 UI 的自动化分开记录：

| 来源选择        | 原生模式                           | HTML5 模式                             |
| --------------- | ---------------------------------- | -------------------------------------- |
| 单个 JPEG       | native-enter/drop 返回正确路径     | 图片字节可解码，原生接收器回传正确路径 |
| 目录            | native-enter/drop 返回正确目录路径 | `isDirectory=true`，原生回传目录路径   |
| JPEG 与目录混合 | 两条路径完整、顺序匹配             | 两个条目可区分目录，两个物理路径完整   |
| 中日文文件名    | 原生路径完整                       | File 名称、图片解码及原生路径完整      |

八个 OLE 用例均返回复制效果 `1`，拖入前核对目标窗口匹配。由此确认 Windows 本地拖放和网页拖放可共用 HTML5 模式，文件和目录均可保留路径。正式入口的格式过滤、只拖目录时提示、混合时忽略目录等行为仍属于后续输入任务。

### 系统剪贴板与大图耗时

Chrome 的“复制图片(Y)”和 Edge 的“复制图像(Y)”均通过真实右键菜单调用，小图、大图各复制并读取 3 次。Edge 最终驱动另记录了系统剪贴板序列号变化。原生格式包括 PNG、CF_DIBV5、HTML、URL 和 Chromium 自有格式；Rust 读取到正确尺寸，并完成 PNG 编码。

以下是 **未优化 debug 实验应用** 的毫秒数；每个尺寸第 1 次为这段序列的首次读测，非干净进程冷启动。这个最小工具没有继承正式应用的 dev 优化配置，不能用编码耗时断言最终产品性能。大图编码输出为 96,011,388 字节，体现该高熵 RGBA 素材和当前编码方式的开销。

| 来源 / 尺寸        | 三次图片读取 ms             | 三次 PNG 编码 ms               | 三次页面往返 ms             |
| ------------------ | --------------------------- | ------------------------------ | --------------------------- |
| Chrome / 1024×768  | 19.83 / 19.57 / 20.08       | 124.85 / 125.73 / 125.91       | 148.3 / 147.8 / 148.5       |
| Chrome / 6000×4000 | 1664.86 / 1666.83 / 1673.37 | 16203.62 / 16285.26 / 16223.38 | 18109.6 / 18153.2 / 18137.3 |
| Edge / 1024×768    | 19.29 / 19.30 / 19.45       | 126.68 / 126.86 / 126.21       | 150.3 / 149.8 / 148.7       |
| Edge / 6000×4000   | 1657.05 / 1637.17 / 1637.19 | 16307.11 / 16268.48 / 16299.81 | 18060.0 / 18022.3 / 18050.2 |

旧 debug 的 Chrome 大图第 1、3 次读取（3 次中有 2 次）格式枚举返回“成功 + 空列表”，三次图片读取均成功。此前报告仅写“不能确定原因”，漏掉了打开失败被库吞掉的风险：后续 release 中 6000×4000 样本全部出现该现象（CLI 28/28，窗口 12/12），其他尺寸为 0/32；枚举耗时中位数约 155ms，而其他尺寸约 0.05ms。`available_formats()` 未传播 `Clipboard::new_attempts(10)` 的错误，所谓 `ok=true` 并不证明打开成功。不能据此判无图；前置枚举和文件探测也会等待，从而掩盖 PNG 直读的占用失败。第 5 项独立直读实验进一步记录实际打开错误码和时序，见后续占用报告。

另用 Win32 API 生成 CF_HDROP 文件列表（含中日文路径）、调整参数标记、普通中日文文本、空剪贴板，由真实 Rust CLI 读取。文件列表与输入完全一致，文本及标记匹配，空剪贴板的格式列表为空，文件/图片/文本读取错误按原样记录。它验证系统格式与库的行为，不代表已通过资源管理器 Ctrl+C 或系统截图来源测试。

### 验收整改：release 与原始 PNG 实测

已在同一 Windows 桌面完成 release CLI 和 HTML5 Tauri 窗口构建，运行结果明确记录 `profile=release`、`optLevel=3`、`debugAssertions=false`。Chrome 本轮已更新到 157.0.8103.38，Edge/WebView2 仍为 156.0.4314.58。原有 debug 可执行文件保留，新增 `artifacts/clipboard-release.exe` 和 `artifacts/intake-html5-release.exe`。完整方法、逐次数据、构建日志及失败教训见 [release 补测报告](spike/intake/evidence/windows/release/README.md)；失败尝试原始记录已从当前版本删除，可从 Git 提交 `3b5df34f` 追溯。

Chrome/Edge 的 54 个真实右键复制样本覆盖旧大小 JPEG、仓库照片放大的 6000×4000 对照，以及本地透明 PNG、WebP。实际读取原始 PNG 的是 32 个样本，其 SHA-256 与独立 Win32 读取一致；另外 22 个仅运行重编码路径，不读取原始 PNG。54 个样本的图片尺寸和规范化 RGBA8 摘要均与来源、Pillow 一致；对照模式的两条路径像素一致。同一剪贴板的独立参考读取连续三次完整字节相等。PNG/WebP 仅补了本地网页的复制测试，真实网站和拖放仍待补。

以下为 release CLI 各 3 次中位数，单位 ms；诊断总计包含完整解码验证、摘要计算和其他格式探测：

| 来源 / 素材       | 旧 get_image（含解码） | 旧 PNG 编码 | PNG 优先诊断总计 | 旧路径诊断总计 |
| ----------------- | ---------------------: | ----------: | ---------------: | -------------: |
| Chrome / 高熵大图 |                 204.11 |      336.99 |           621.28 |         918.35 |
| Edge / 高熵大图   |                 194.35 |      350.82 |           622.41 |         939.04 |
| Chrome / 放大照片 |                 215.97 |      235.13 |           577.61 |         771.84 |
| Edge / 放大照片   |                 215.52 |      239.16 |           612.61 |         789.05 |

实际 release Tauri 窗口另完成 Chrome 的 18 组按钮/IPC 读测并导出原生 JSON。高熵大图的 PNG 优先页面往返为 **759.3 / 590.1 / 644.8 ms**，旧重编码为 **920.4 / 923.4 / 916.5 ms**，均包含完整验证和摘要。这些是诊断工具的耗时；旧 debug 约 18 秒不能用作正式粘贴性能结论，正式导入写盘、缓存清理和编辑器解码/渲染仍未测。

高熵大图原始 PNG 为 **72,171,482 字节**，旧重编码为 **96,011,388 字节**，减少约 24.8%；但相对源文件的磁盘膨胀不能只用这一张图的 3.1 倍概括：

| 素材          | 源文件字节 | 浏览器 PNG 字节 | 相对源文件倍数 |
| ------------- | ---------: | --------------: | -------------: |
| 高熵大 JPEG   | 23,288,788 |      72,171,482 |          3.10× |
| 放大照片 JPEG |  4,973,219 |      32,632,178 |          6.56× |
| 照片 WebP     |  1,228,342 |       8,697,412 |          7.08× |

对两张大 JPEG，直读比重编码只省约 17–25%，小图反而略大。实测仍支持保留浏览器 PNG、避免重编码和按稳定字节哈希去重，但这不能解决 `imported/` 只增不减；粘贴比保留源文件的拖入更占空间。这是需要向 はく 说明的产品代价，用户已在 PLAN.md 第 6.4 节要求设置提示。本轮没有实现正式输入或清理机制。

7 个生成异常/后备用例另有明确边界：无 PNG 的 DIBV5 BI_RGB 可成功回退；V5 头内掩码的 BI_BITFIELDS 生成样本能被 Pillow 解码，但当前 Rust BMP 依赖报缓冲区不足。此前将其定为“BMP 兼容性缺口”过早：库注释援引微软文档，预期头部后还有 12 字节掩码，而样本没有，应先排除素材布局问题，再用真实系统截图验证，不据此修改依赖。损坏 PNG 加已单独证明可读的 BI_RGB 时，库报 PNG 错误而不继续回退，这是另一个已确认的库行为。截图仍未测；macOS `public.png` 仍只有源码依据，待人工实测。

### 第 5 项：复制后的占用和无前置探测直读

Windows 本项已在同一真实桌面补测并经用户审计通过：**114 条首次序列变化起点样本、54 条复制菜单释放起点样本、10 条生成控制，共 178 条有效实验记录**。它们包含预期的读取失败，不能把“实验完成”解释为立即粘贴总能成功。方法、完整时序、明确打开错误码、源文件快照和可独立复算的汇总见 [占用实测报告](spike/intake/evidence/windows/contention/README.md)。macOS 第 5 项仍未测，阶段 1 整体仍未通过。

原库直读前不枚举格式、不读文件/文本、不调用 `has()` 或显式打开；Rust 读取器在复制前已待命。单次显式打开和纯观察为另外的对照，避免诊断本身先等过占用期。PNG 完整解码及摘要在观察窗口结束之后执行。

| 起点与大图用例（Chrome/Edge，两张 6000×4000 图，各档各 3 次） | 结果                                             |
| ------------------------------------------------------------- | ------------------------------------------------ |
| 首次序列变化后 0 / 50 / 150 / 350ms 直接读 PNG                | 48/48 失败；失败后立即单次显式打开均捕获错误码 5 |
| 首次序列变化后 700 / 1500 / 3000ms 直接读 PNG                 | 36/36 成功，PNG 完整且与来源和后续参考字节相同   |
| 菜单释放后 200 / 350ms 直接读 PNG                             | 24/24 失败；随后显式打开均捕获错误码 5           |
| 菜单释放后 700ms 直接读 PNG                                   | 12/12 成功，PNG 完整且字节一致                   |

12 次显式打开轮询在首次序列变化后约 **553–614ms** 首次成功；全部浏览器样本最后一次序列变化距菜单释放最晚约 **889ms**。因此本机数据支持保留 **3 秒作为打开等待预算候选**，但不是所有机器/网站/macOS 的上界，也不等于能硬中止同步 `GetClipboardData`。3.5 秒持锁控制中，3 秒预算后仍明确打不开，不能当作 `none`。

**200ms 静默不能单独判完成。** 12 条纯观察都出现序列号静默 200ms、浏览器仍持锁且之后继续变化；两条 Edge 高熵样本连 500ms 静默也不是完成信号。必须结合显式打开、序列复核和再次读取；本轮没有实施或验收正式六态流程。库的错误文本也不能用于分类：100ms 持锁控制在锁已释放后仍返回含代码 5 的 PNG 错误，随后显式打开却已成功。

另已实测 **18/18 个菜单释放后约 0ms 的调用**：PNG 读取失败，但随后的旧 `RapidRAW:adjustments` 标记读取成功，之后均取得本次图片。这是浏览器尚未发布新剪贴板内容的阶段，连小图也存在；实际起点比鼠标释放晚约 0.013–0.033ms，属于极早调用，不代表常见用户延迟分布。新版 PLAN 6.4 已增加焦点后 500ms 保护（暂定）、单次打开加 50ms 重试，以及首次空/失败后隔 200ms 完整重读；200ms 是重读间隔，不是完成信号。这些设计尚未实施或实测，后台写入或发布晚于 500ms 仍是边界。**本实验未实际应用任何调整参数**，不能写成已复现正式应用错误套用，也不能把旧标记可读当作正式方案已安全。

审计还发现非浏览器打开者。实机进程创建时间与服务查询确认，PID 13760 为承载 `cbdhsvc_101adc` 的 `svchost.exe`，181 段打开覆盖全部 168 个浏览器用例，包括小图；观测边界为菜单释放后约 233–1261ms，最长一段约 167ms，段前后序列号不变。另外确认 GameViewer、RadeonSoftware、DefenderSessionHelper 和两项 HONOR 程序。完整身份、统计口径和原始查询见占用报告；打开不等于写入，首次打开成功或序列号稳定也不保证此后不会再次占用。后续 Windows 补测使用独立进程观察脚本，Mac 补测也须记录程序名及归属限制。

### 原始证据与验收边界

- [浏览器最终拖放与 Edge 剪贴板](spike/intake/evidence/windows/windows-final.json)：以可信源端事件及有效目标窗口为准；文件中失败的 Explorer 自动化行不算通过。
- [Chrome 剪贴板序列](spike/intake/evidence/windows/windows-automation.json)：只引用其中真实右键复制成功的 Chrome 数据；这次早期尝试的拖放缺少有效源端事件，不能用于兼容性结论。
- [AdditionalObjects 最终接收](spike/intake/evidence/windows/windows-additional-final.json)：含本地文件输入的真实路径回传、网页 File 的明确错误、后续 IPC/导出成功。
- [Win32 系统剪贴板格式](spike/intake/evidence/windows/windows-system-clipboard.json)：明确标记生成来源。
- [Windows Shell 原生拖放](spike/intake/evidence/windows/windows-shell-result.json)：八个真实 OLE 用例，包括 HTML5 的目录标记、混合列表及回传物理路径。
- 早期 Explorer UI 自动化落点未匹配目标窗口，UIA 元素还曾失效；这些是测试驱动失败，不是产品不支持本地拖入的证据。实际资源管理器拖动仍需有效复验。

## 剩余验收及未处理问题

- macOS 已有旧版实测及本轮修复版的部分真实构建／GUI 结果，包括真实 RAW 路径；尚未完成阶段验收，当前结果与余项见 [Mac 记录](spike/intake/evidence/macos/README.md)。Windows 尚有资源管理器单图、纯多图、真实 RAW、目录、混合选择的实际拖入及 Ctrl+C、网页 PNG/WebP/真实网站拖入、“复制图片地址”及系统截图用例待补。Shell 的 JPEG 加目录混合选择不能替代纯多图；占位 `.RAW` 不能替代真实 RAW。
- Windows 已选定并验证 HTML5 加原生路径桥接；macOS 候选已有部分实测，输入方案整体仍未定案。不能据此宣布跨平台阶段完成或第一版仅支持网页粘贴。
- 独立窗口未挂载编辑器的 @dnd-kit 面板/快捷条，正式输入接入时仍须实测拖放冲突。本次不修改正式功能。
- 任务 7 的构建/Clippy 通过范围是独立实验应用。后续任务 1 已另做 Windows 正式应用 release 构建、交付特性的 Clippy 及基线，见 BASELINE.md；Windows all-features、已有前端检查错误及其他平台限制在那里单列，没有据此声称全库 CI 通过。
- 第 5 项已完成 Windows 占用和直读补测；macOS 同项、真实截图后备，以及在途复制尚未发布时的参数应用边界仍待验收或方案明确。`busy/failed` 不回退参数的产品规则没有在正式应用中实施；任务 10 仍禁止开始。

## 任务 7 验证工具补齐（2026-12-06）

本轮只修改独立验证工具、客户端构建工作流及相关文档。正式应用的 `src/`、`src-tauri/`、依赖与 Android 流程没有改动；没有开始任务 7.5、8 或 10。

- 新增 `src-tauri/examples/clipboard_macos_timing.rs`。进程预建剪贴板上下文，通过有界 NDJSON 命令输出 started、ready、result，支持首次 changeCount 变化、ready 输出完成、外部 go 接收三种锚点，以及独立 direct/observe 对照。direct 的首个内容操作是 `get_buffer("public.png")`；不枚举格式、不读文件/文本、不回退位图，完整 PNG 解码和字节/像素摘要在观察线程停止后执行。记录单调纳秒与 UTC 关联、计数查询区间、采样最大间隙和读前读后计数。外部 go 不冒充真实菜单时间，changeCount 不用于认定完成或访问者身份。
- `web/probe.js` 为 HTML 事件增加 `isTrusted`、内部拖动状态，为原生事件标注来源；剪贴板读取防重入。导出时冻结完整数据快照，`snapshot.complete`、`pendingCount` 和 pending 列表明确尚未完成的图片解码、系统读取、注册或路径回传，页面也显示提示；不会因悬挂的解码永久阻止导出。AdditionalObjects 注册失败后可重试，路径回传按请求 id 关联，Rust 端在磁盘路径转换失败时也保留上下文，避免把失败误当成仍在等待。
- Mac 客户端打包加入 `clipboard-macos-timing` 及独立的 [操作说明](spike/intake/MACOS-TIMING.md)。CI 增加前端记录逻辑测试、Rust 格式、核心/示例单元测试和各目标平台 Clippy；仍保持 Windows、Mac ARM64、Mac Intel 三份客户端。
- 核对任务清单指定的 10 个旧 JSON 及 `contention/prior-attempts.zip` 均已在此前提交删除，三份 Windows README 已保留失败教训和 Git 历史来源，本轮无需重复删除。没有修改任何已有有效原始测量 JSON。

本轮实际执行环境为 Linux x86_64、Rust 1.100.1。以下检查通过：

| 命令/检查 | 结果与边界 |
| --- | --- |
| `spike/intake/`: `npm run check`、`npm test` | JS 语法通过；9 项 Node VM/最小 DOM 测试通过，覆盖可信度/内部拖动记录、读取互斥、注册失败重试、异步诊断与快照隔离；测试中的 Tauri/DOM 是模拟对象，不能代替真实 WebView 输入 |
| 实际 Chromium 页面冒烟（本机已有 Playwright Core） | 合成 DOM 拖放被标为 `isTrusted=false` 和内部拖动，浏览器实际解码 2×1 PNG，点击导出得到完整 JSON 快照、无页面异常；不涉及真实系统拖放或 Tauri。旧基线记录中的临时 Playwright 模块路径已失效，改用现有本地模块后成功，未增加项目依赖 |
| `src-tauri/`: `cargo test --locked --offline --no-default-features --lib --examples` | 3 项已有 PNG 测试及 8 项新协议/时序记录/PNG 验证测试通过；Mac 原生模块不在 Linux 编译范围内 |
| 同目录 `cargo check --locked --offline` | Linux 完整 desktop 探针检查通过 |
| 同目录 `cargo clippy --locked --offline --all-targets -- -D warnings`、`cargo fmt -- --check` | 通过；包含 Linux desktop、库和示例，不覆盖 Mac/Windows 特有模块 |
| 同目录运行 `cargo run --locked --offline --no-default-features --example clipboard_macos_timing` | 在 Linux 输出明确 unsupported JSON，退出码 1；不是 macOS 读取成功 |
| Python 编译检查与打包配置检查 | `package-clients.py` 语法通过，Windows/Mac × native/HTML5 四种配置的拖放开关、标识和 bundle 设置符合预期；未在 Linux 伪装生成目标平台安装包 |
| 文档链接、证据 JSON、`git diff --check` | 7 份文档本地链接有效，32 个已有证据 JSON 均可解析，无空白错误 |

另通过 GitHub API 核对旧提交 `ab016af8` 的 [客户端构建 42467292857](https://github.com/tursom/RapidRAW/actions/runs/42467292857)：Windows x64、Mac ARM64、Mac Intel 均成功。它不包含本轮改动，只证明旧版客户端可构建，不能作为新增时序探针的编译或输入证据。本轮没有推送或触发远程构建。

独立只读技术复核未发现可确认的 P1/P2 问题，并复跑上述 9 项前端、11 项 Rust 测试、完整 Linux Clippy、格式及打包配置检查。复核结论同样不覆盖 Mac 原生模块和 Windows COM 的目标平台编译或真机输入。

**未测及阻塞：**本轮 `pc.lan` 和 `pc` 都因 DNS 无法解析而未连接成功，未补跑 Windows 真实桌面。Mac 保持此前人工补测决定；本机没有 macOS SDK/目标标准库，新增 Mac 原生模块仍待目标平台构建和 Safari/Chrome 真机操作。Windows 资源管理器、真实 RAW、纯多图、系统截图、图片地址及真实网站拖放的既有缺口继续有效。3 秒等待预算、500ms 焦点保护和 200ms 重读间隔没有在 Mac 实测，不能宣布方案已验收；任务 7/阶段 1 保持待验收，任务 10 继续禁止开始。
- 完成目标平台矩阵、填入原始 JSON 和耗时并确定方案后，才能把阶段 1 标为完成。
