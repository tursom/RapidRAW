# 任务 11：桌面端直接进入编辑器

分支 `task11/editor-only`，基于 `d59d5e19`。本次是前端改造。不删除 Android 图库，不改历史索引或磁盘数据格式，不实现任务 12 的原图重新定位。

## 入口与状态

- `src/App.tsx`、`src/hooks/{useAppInitialization,useAppNavigation,useHistoryLibrary,useImageLoader}.ts`：桌面不挂载 `LibraryView`，不恢复旧目录、固定文件夹或相册。外部打开优先；在历史加载期间到达的打开请求不会被恢复覆盖。正常恢复上次活动项，记录失效时选列表最后一项。独立加载已有的大、小缩略图，首次有预览时在后台读取元数据，给预览留出绘制机会再解码原图。预览报错直接继续，隐藏窗口等异常最多等 250 ms，不是原图解码超时。加载失败保留快捷条条目、清除失败选择；移除最后一张时使在途选择失效并清空画布。社区返回和 Escape 不回图库。
- `src/components/views/{EmptyEditor,EditorView}.tsx`、`panel/{BottomBar,Filmstrip}.tsx`：空画布支持多文件选择，复用任务 10 的 `intake_paths`，不导入文件夹。粘贴提示跟随改键。保留空快捷条、评分和调整复制粘贴控件，无图时禁用相应操作；移除快速筛选。
- `src/store/useUIStore.ts`、`panel/{PanelSwitcher,SidePanelArea}.tsx`、`panel/right/{ControlsPanel,CurvesPanel,PresetsPanel,MetadataPanel}.tsx`：过滤旧布局和强制选中的图库面板；保留曲线、预设工具条和调整面板。无图不能编辑、打开信息和导出、保存或覆盖预设；保留预设管理和社区入口。信息中保留评分、颜色、旗标，隐藏普通标签编辑。
- `src/window/{TitleBar,WorkspaceActions}.tsx`、`panel/editor/EditorToolbar.tsx`、`panel/library/LibraryHeader.tsx`：按用户决定，设置旁保留后台任务菜单和 AI 队列控制，不提供从任务跳到图库的操作。系统边框或窗口全屏时用编辑器工具栏；空画布、社区和隐藏工具栏的画布全屏也有入口。设置浮层不依赖根目录，保留首次存储位置询问。按用户决定，设置只读本机版本，不再从桌面落地页检查或下载上游发布。
- `panel/SettingsPanel.tsx`、`panel/settings/DataManagementSettings.tsx`、`src/components/immich/{ImmichExportOptions.tsx,useImmichEvents.ts}`、`src/hooks/{useKeyboardShortcuts,useAppContextMenus}.ts`、`src/utils/keyboardUtils.ts`：过滤旧图库功能、Immich、标签、联机拍摄、外部编辑等入口，快捷键显示、冲突检测和执行统一过滤。旧配置不删除。保留编辑 AI、存储迁移、网页图片目录。`src/i18n/locales/{en,zh-CN}.json` 补齐空状态文案。

## 本轮验证

Linux，从仓库根目录执行。浏览器脚本通过 `PLAYWRIGHT_MODULE` 指向已有的 Playwright `index.mjs`，装在仓库内时可省略。测试以 Tauri mocks 挂载主窗口，不使用用户照片。

```sh
npm run build -- --outDir /tmp/rr11.scIoHH/build2
npm run i18n:runtime-check
node spike/history/editor-only.mjs
node spike/history/filmstrip.mjs
node spike/history/intake.mjs
node_modules/.bin/eslint spike/history/{editor-only,filmstrip,intake}.mjs
node_modules/.bin/tsc --noEmit --pretty false
node_modules/.bin/eslint src -f json
npm run i18n:check
```

- 生产前端构建通过，有大包警告。改动代码 Prettier、三个浏览器脚本 ESLint 和 `git diff --check` 通过。17 语言运行时检查通过，1,890 个复数解析和 31,440 组占位符；模拟界面检查了德语缺失键回退英文以及 Mac 中文提示。
- 新增 `editor-only.mjs`：模拟 Windows 首次存储询问及不能 Escape 关闭、选择留在系统盘、空状态和禁用按钮、旧目录和旧快捷键、取消选图、多选、加载失败、历史预览先于原图完成、外部启动路径优先、设置三页和本机版本、任务队列恢复、画布与快捷条菜单、社区及 Escape 返回、信息和导出弹窗、系统边框和两种全屏、800×600 及 480×830 入口、模拟 Mac 快捷键和 Android 继续会话入口。通过。`filmstrip.mjs` 增加移除最后一张后的空状态断言；`intake.mjs` 不再伪造图库根目录，改点设置按钮。两套回归通过。
- **未全绿**：从 `d59d5e19` 导出 `src` 和检查配置，使用同一依赖比较。TypeScript 43 → 40 项；`eslint src` 798 → 792 个错误，41 个警告不变。按文件和错误码/规则比较未增加。`npm run i18n:check` 提取阶段失败：有既有排序及缺键差异，另 15 个语种也没有本次新增的六个翻译，使用英文回退。

## 待验收

没有在 Windows、macOS、Android 原生构建或真机上跑本次改动，没有重做真实目录迁移、剪贴板、WebView 拖放、联网社区预设、AI 队列或磁盘重启测试。请在隔离数据上核验标题栏拖动与按钮、窗口全屏、不同 DPI 和窄窗、预览实际像素与首帧顺序、文件选择器、首次询问与迁移、旧配置和真实键盘操作。任务 7 与任务 10 的平台缺口仍保留。源文件丢失、重定位和损坏恢复按任务 12 单独处理。
