# 任务 10：桌面输入入口

分支 `task10/image-intake`，基于任务 9 的 `88964d3f`。用户允许在任务 7 补测尚未完成时提前开发。**这是实现和 Linux 验证记录，不是阶段 1 或任务 10 的目标平台验收结果。** 见 [SPIKE.md](../../SPIKE.md)。没有移除图库或实现缺图交互。

## 实现范围

- `src/App.tsx`、`src/hooks/useImageIntake.ts`：主窗口拖入提示、禁止拖放导致页面导航、忽略窗口内部拖动；无文件的 URL 不下载。Windows 使用 HTML5 + WebView2，macOS/Linux 暂保留原生路径。macOS 目前没有额外的浏览器图片字节桥接。
- `src-tauri/src/lib.rs`、`drop_paths.rs`：只关闭 Windows 主窗口的原生拖放，异步安装 UI 线程 COM 接收器。只接受正式 `http://tauri.localhost`，debug 额外接受 `http://localhost:1420`。按请求 ID 对应回复，注册/路径失败或超时不读取本地文件内容。只有 WebView2 明确拒绝非磁盘 File 后才以二进制 IPC 导入，混合批次逐项区分。错误措辞依赖已观察的 WebView2 实现，其他版本需验证。
- `src-tauri/src/history.rs`、`history/imports.rs`、`src/hooks/useHistoryLibrary.ts`：按文件类型和实际路径过滤，目录不递归，混合输入跳过目录，打开最后一张有效原图。走原来的历史添加、去重、副本恢复、指纹匹配、滚动和选择逻辑。沿用 128 MiB、单边 32,768、总计 6,400 万像素导入上限，网页和剪贴板图片都用现有的 `history/imported/` 存储。
- `src-tauri/src/intake_clipboard.rs`、`Cargo.toml` 和锁文件：在后台读取，返回 `files/image/marker/none/busy/failed`，不把像素回传前端。主窗口焦点保护暂为 500 ms，之后尝试打开或复核版本，繁忙时隔 50 ms 重试，未命中时隔 200 ms 完整重读，重试预算 3 s。先文件，再 PNG，再 DIB/TIFF，最后处理文本。已验证的 PNG 在版本确认后原样保存，不重复解码。剪贴板标记写入失败会重试两次。
- 与探针的区别：Windows 使用 `clipboard-win` 单次打开，在该次打开内检查大小并通过 `RawData` 取 PNG，避免 `clipboard-rs` 的二次打开重试。macOS 使用 `NSPasteboard`、`changeCount` 和 `dataForType`，先检查数据大小再复制。DIB/TIFF 通过受限解码和有上限的 PNG 编码替代无上限的 `get_image()`。未知或混合表示无法安全归为纯文本时保守返回 `failed`。Linux 使用 X11 `clipboard-rs`，无可靠跨应用修订号。
- `useEditorActions.ts`、`useKeyboardShortcuts.ts`：保留可改键的 `paste_adjustments` 动作和输入框原生粘贴，等调整标记写完再读。忙、失败、异常或未知结果不套用参数；等待中切图、改变选择或重新复制后丢弃调整粘贴。底栏和右键粘贴调整仍不读系统剪贴板。设置页通过 `SettingsPanel.tsx` 和 `settings/DataManagementSettings.tsx` 更新快捷键说明、提供打开网页图片文件夹的入口，补充 `en/zh-CN` 文案。

## 本轮验证

从仓库根目录运行，Playwright 通过 `PLAYWRIGHT_MODULE` 指向本机已有的 `playwright/index.mjs`。X11 测试只能在独立 Xvfb 下单独执行，会写入隔离显示器的剪贴板和临时数据目录。

```sh
npm run build -- --outDir /tmp/rr10.e98FvM/build
npm run i18n:runtime-check
node spike/history/intake.mjs
node spike/history/filmstrip.mjs
node_modules/.bin/eslint src/hooks/useImageIntake.ts src/hooks/useHistoryLibrary.ts spike/history/intake.mjs
node_modules/.bin/tsc --noEmit --pretty false
git diff --check
cd src-tauri
export CARGO_PROFILE_DEV_DEBUG=0
cargo fmt -- --check
cargo test --locked --offline --lib -j 8
xvfb-run -a env RAPIDRAW_XVFB=1 cargo test --locked --offline --lib -j 8 isolated_x11_clipboard -- --ignored --nocapture
cargo clippy --locked --offline --lib --tests -j 8 -- -D warnings -A clippy::needless_range_loop
```

- Linux Rust 常规 87 项通过，另 1 项默认忽略的隔离 X11 测试单独通过。含路径过滤、稳定读和重读、版本变化、锁占用、标记重试、损坏 PNG、DIB 尺寸限制。X11 实际测试覆盖焦点等待、标记、普通文本、文件 URI 列表、损坏 PNG、原字节落盘和去重。
- Chromium 两个脚本通过。`intake.mjs` 挂载实际应用，模拟 IPC 和 WebView2，覆盖混合拖入、错 ID、内部拖动、仅 URL、桥接失败、二进制传参、重复打开、输入框、标记写入中立即粘贴、失败/繁忙、切图、并发、模拟原生拖入、Cmd+V、改键、底栏和设置入口。它不等价于原生 WebView 测试。
- Vite 生产构建通过（大分块警告），17 语言检查、改动文件 Prettier、Rustfmt、差异空白检查通过。改动既有 TS/TSX 文件的 ESLint 诊断对比 199 → 197，未新增；新 Hook 和脚本通过。`tsc` 仍有 43 项诊断，与任务 9 的文件及错误码一致。严格 Clippy 仍有 `focus_stacking.rs:1917,1936` 两处原有 `needless_range_loop`，仅放行该项后通过。
- `cargo tree --locked --target <target> --depth 1` 检查了 Windows x64 MSVC、macOS arm64/x64 和 Android arm64 的目标依赖。Android 没有新增剪贴板依赖。没有在这些目标上编译运行正式应用，未跑完整 CI。

## 验收前待补

1. Windows 正式应用：实拖资源管理器的真实 RAW、多图、混合目录和中日文路径；Chrome/Edge 真实网站 JPEG、PNG、WebP，大图字节、桥接错误、窗口内拖动、查看器隔离。确认重复拖入选中原图而非恢复的最后一个副本。
2. macOS 正式应用：访达本地路径优先，Safari/Chrome 网页拖入方案仍待任务 7；实测系统权限、截图、TIFF 后备和大图 `changeCount`。当前不能宣称支持 Mac 网页图片拖入。
3. 双平台核对大图复制后立即切回、第三方占用 100 ms / 3.5 s、原始 PNG 字节、影像编辑恢复、迁移后再粘贴和重启。焦点保护不能排除发布晚于 500 ms 的旧标记，重试预算不是对同步系统调用的硬中断。不要将 Linux 或模拟结果填作目标平台通过。
4. Android 回归、正式安装包和完整 CI 仍待执行。只用测试副本，不使用私人照片或剪贴板内容。
