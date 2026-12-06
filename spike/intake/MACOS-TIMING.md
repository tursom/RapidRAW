# Mac 原始 PNG 与 changeCount 时序补测

`clipboard-macos-timing` 是独立命令行探针，只读取剪贴板和诊断信息。它不导入图片、不修改剪贴板，也不应用调整参数。GUI 的“读取系统剪贴板”按钮包含格式和文件探测，不能代替本探针。

在已登录的 Mac 桌面运行与 CPU 架构对应的下载包。源码构建方式为：

```sh
cd spike/intake/src-tauri
cargo build --locked --release --no-default-features --example clipboard_macos_timing
```

源码产物名为 `target/release/examples/clipboard_macos_timing`；下载包里的文件名为 `clipboard-macos-timing`。以下命令以下载包为例。先为本轮选择一个不存在的文件名，再启动；`tee` 会覆盖同名文件，不能复用旧名字。

```sh
./clipboard-macos-timing | tee macos-safari-large-delay0-run1.ndjson
```

终端先输出 `started`，说明剪贴板上下文已经创建。每次在同一个终端输入一行 JSON 命令，看到 `ready` 后再切到浏览器，用真实菜单“复制图像”。保留浏览器名称、版本、页面和图片 URL、图片尺寸，以及本轮是否为进程首次读取。不要在观察期间另外复制文本或读取其他格式。

```json
{"command":"sample","id":1,"mode":"direct","trigger":"change-count","delayMs":0}
```

`change-count` 等待首次观察到 `NSPasteboard.changeCount` 变化，再等待 `delayMs`，直接调用 `get_buffer("public.png")`。读取前不枚举格式、不读取文件、文本或位图，也不调用 `has()`。结果记录读取前后的计数、耗时和变化序列；完整 PNG 解码、字节 SHA-256 和 RGBA8 SHA-256 在观察窗口结束后才进行。

`id` 必须是整数，用来和本轮素材、来源及操作记录关联；下一次操作使用新 id。每次等待 `result` 后才能开始下一条命令。没有发生计数变化、PNG 格式缺失或读取失败也是有效观察，原样保存错误，不要填成“无图片”或“忙”。默认等待复制触发最多 10 秒，观察窗口为起点后 3.4 秒；可在命令里指定 `waitTimeoutMs`（1–30000）及 `observeMs`（1–10000），`delayMs` 必须小于 `observeMs`。输入空闲超过 60 秒会以错误结束；正常完成后在终端按 Ctrl+D 结束 stdin，让探针正常退出。

至少覆盖 Safari、Chrome 的小图和 6000×4000 大图；每种来源、尺寸、延迟分别重新复制三次。建议延迟档为 0、50、150、350、700、1500、3000ms。再用独立的新复制操作运行纯观察对照：

```json
{"command":"sample","id":2,"mode":"observe","trigger":"change-count","delayMs":0}
```

`observe` 只查询 changeCount，不读取图片。将它与 `direct` 的变化序列对比，观察读取是否影响供数。观察到静默一段时间或首次计数变化，都不能证明复制已经完成。该探针不会把错误文本解析成产品的 `busy`、`failed` 或 `none`。

另支持 `trigger:"immediate"`（从 ready 输出完成开始）和 `trigger:"external"`（ready 后等待 stdin 的独立一行 `{"command":"go","id":3}`，id 必须与 sample 相同）。外部自动化可在真实复制触发后发送该命令，但探针记录的是收到 go 命令的时间；没有独立记录复制触发时间并校准时钟时，不能把它称为“菜单释放起点”。人工切回终端输入 go 的时间也不能用来量化复制后立即读取。

`public.png` 不存在时，仍需用 GUI 或普通 `clipboard` CLI 单独测试 Safari TIFF、系统截图的位图后备路径。不要把这些操作插入本探针的直读之前。读取失败后也不会退回文本或参数标记。

测试前后保存 UTC 时间和不含命令行参数的进程快照：

```sh
date -u
ps -axo pid=,ppid=,lstart=,comm=
```

在来源浏览器退出前再保存一次快照，以免 PID 复用。进程列表不证明这些程序访问过剪贴板，changeCount 也不标识访问者；不能据此猜测占用来源。计时中的系统读取是同步调用，等待和观察窗口有上限，但不能硬中止已经开始的系统调用。

提交补测结果时保留原始 NDJSON、BUILD.json、系统与浏览器版本、素材信息和对应 GUI JSON；只提交最终有效序列，失败驱动尝试留在工作目录。探针构建成功和协议单元测试通过，都不代表 Safari/Chrome 真机用例已经通过。
