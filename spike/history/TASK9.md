# Task 9: desktop history filmstrip

Branch `task9/history-filmstrip`, based on `7802a5e4`. Uses the Task 8 backend without changing it.

## Integration

- `src/App.tsx`, `src/hooks/useAppInitialization.ts`, `useAppNavigation.ts`, `useHistoryLibrary.ts` and `src/components/views/LibraryView.tsx`: resolve explicit launch requests before resuming history, skip old folder preload on resume, seed both thumbnail sizes, listen for updates, and restore the transitional gallery on return. A single-click gallery preview is not an open. External reopens call `history_add` even for existing originals to recover removed copies. Filmstrip selection alone doesn't re-add copies.
- `src/store/useLibraryStore.ts`, `src/components/ui/AppProperties.tsx`, `src/hooks/useSortedLibrary.ts` and `src/components/panel/Filmstrip.tsx`: use index order, bypass grouping, filters and sorting, show status badges and scroll to reopened items. `isHistoryMode` on the library store describes the **active list**, not the desktop layout preference.
- `src/hooks/useAppContextMenus.ts`, `useKeyboardShortcuts.ts`, `useFileOperations.ts`, `useProductivityActions.ts`, `src/components/panel/SettingsPanel.tsx` and `src/i18n/locales/{en,zh-CN}.json`: non-destructive removal, restricted menus and file shortcuts, rename/copy synchronization, opening saved frames and collages. Desktop gallery image deletion also routes to history; there is no desktop folder-delete menu. Android keeps its original file commands.

## Linux verification

From the repository root:

```sh
npm run build
npm run i18n:runtime-check
PLAYWRIGHT_MODULE=/root/.cache/rapidraw-browser-checks/node_modules/playwright/index.mjs node spike/history/filmstrip.mjs
CARGO_PROFILE_DEV_DEBUG=0 cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib -j 8 history::
CARGO_PROFILE_DEV_DEBUG=0 cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib -j 8 central_gallery_edits
git diff --check
```

Passed: Vite build (large chunk warning), runtime checks for 17 locales, Chromium app smoke test, 6 Rust history tests and 1 isolated gallery test. The browser script uses Playwright with Chromium; omit `PLAYWRIGHT_MODULE` if Playwright resolves locally. It mounts the real React app with mocked IPC, synthetic previews and an in-memory index, not user photos. It checks restore despite saved filters, no redundant thumbnail queue on warm start, edit thumbnail URL updates, late updates after removal, context menus, creating and recovering a copy, frame and collage dialogs, external opens, repeated selection, Delete, simulated macOS Cmd+Backspace, multi-selection and last-item removal. This does **not** prove native asset loading, disk saves, or restart timings.

Prettier passed for changed code. ESLint passed on `Filmstrip.tsx`, `useHistoryLibrary.ts` and the smoke test; comparison of touched existing TS/TSX files against the base with the ESLint API showed no increase per file, but pre-existing diagnostics remain. `tsc --noEmit` is not clean (57 diagnostics on the base, 43 after changes, including existing settings animation types and dynamically built color translation keys). Full CI was not run.

## Still to verify

Use disposable copies on Windows and macOS. Check cold and warm native restart, thumbnail pixels and generation counts after edits/cache cleanup, fast switching and real keyboard events. Snapshot source directories and central edits before/after local, imported and virtual-copy removal, rename, re-add, frame and collage saves. Confirm the two outputs live under `history/imported/`. Test Android separately. No native or hardware acceptance is claimed here.

Task 10 adds drop/paste; use the explicit reopen path when the source is already present. Task 11 replaces the temporary return to gallery after the last removal with the dedicated empty state. Task 12 handles unavailable originals and relocation; this change only renders their badge.
