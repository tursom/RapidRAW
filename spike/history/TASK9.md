# Task 9: desktop history filmstrip

Branch `task9/history-filmstrip`, based on `7802a5e4`. The initial integration (`08577da3`) used the Task 8 backend unchanged. The review fixes below also update desktop metadata and partial rename handling in Rust.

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

## Review fixes (9-01 through 9-04)

- **9-01:** `pendingDataWrites.ts`, `useEditorActions.ts`, `useImageProcessing.ts`, `useFileOperations.ts` and `useAppContextMenus.ts` use an edits-only save barrier before desktop renames and virtual copies. It drains pending adjustments and auto-sync, retries previous failures once, and rejects the operation if a save still fails. It does not trigger workspace or preset saves.
- **9-02:** `file_management.rs` returns `{ message, renamed }` on partial failure, after syncing completed moves. `useFileOperations.ts` applies only those source mappings to the selection and active image (including virtual copy suffixes), refreshes the list, and reports the partial result. Completed moves are not rolled back. Other failures remain strings; success remains an ordered path array.
- **9-03:** `file_management.rs` and `history.rs` publish successfully saved ratings, flags and tags to the index without waiting for a thumbnail event. `useLibraryActions.ts` orders desktop metadata writes; `useHistoryLibrary.ts` waits for them and discards snapshots that raced a new write. `history/tests.rs` checks a virtual copy against its original, stale validation, loading, persistence and clearing labels.
- **9-04:** `useHistoryLibrary.ts` uses the requested active path during removal, not the previous image still displayed during a cache query. `useAppNavigation.ts` drops superseded cache replies.

Additional Linux checks from the repository root:

```sh
node spike/storage-location/pending-writes.test.mjs
CARGO_PROFILE_DEV_DEBUG=0 cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib -j 8
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
CARGO_PROFILE_DEV_DEBUG=0 cargo clippy --offline --locked --manifest-path src-tauri/Cargo.toml --lib --tests -j 8 -- -D warnings -A clippy::needless_range_loop
```

Passed: 79 Rust tests, the pending-write contracts, formatting, Clippy with the existing range-loop allowance, Vite production build, 17 locales, and two consecutive Chromium runs of `filmstrip.mjs` with the four regression scenarios. Chromium uses simulated IPC failures, delayed replies and synthetic images; the Rust storage roundtrip uses real temporary files. No additional ESLint diagnostics on the touched scripts and hooks (61 before and after); TypeScript still reports 43 diagnostics with the same files and error codes as `08577da3`.

## Still to verify

Use disposable copies on Windows and macOS. Check cold and warm native restart, thumbnail pixels and generation counts after edits/cache cleanup, fast switching and real keyboard events. Snapshot source directories and central edits before/after local, imported and virtual-copy removal, rename, re-add, frame and collage saves. Confirm the two outputs live under `history/imported/`. Test Android separately. No native or hardware acceptance is claimed here.

Also verify real disk write failures and a batch rename interrupted by a locked file on the target platforms. Task 10 adds drop/paste; use the explicit reopen path when the source is already present. Task 11 replaces the temporary return to gallery after the last removal with the dedicated empty state. Task 12 handles unavailable originals and relocation; this change only renders their badge.
