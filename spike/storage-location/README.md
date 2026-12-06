# Task 7.5 — data storage location

The desktop feature is implemented. Final acceptance is **pending Mac migration checks** because that host became unreachable during verification. The final Windows isolated build passed real copy/restart/retain/delete/restore and missing-custom headless checks. This report distinguishes native observations, temporary-filesystem tests, browser contract tests, and work still requiring a machine. Task 8 history storage and task 10 web-image flows are outside this change.

## Implementation

- `src-tauri/src/storage_location.rs` reads the fixed OS-config pointer before constructing Tauri, applies `AppDirectoriesOverride::Root`, handles missing custom storage with native Retry/Choose/Exit (headless errors exit 2), and exposes the settings commands. The first Windows choice is limited to fresh installations with a non-system fixed disk.
- `storage_location_core.rs` owns path validation, markers, pointer publication, checked staging, cancellation, recovery and deletion authority. Copy verifies file sizes and BLAKE3 and checks the source again before publication. Existing marked destinations require explicit use-data confirmation. They are never merged or overwritten.
- The fixed pointer stays in `dirs::config_dir()/identifier/data-location.json`. Restoring into a default directory containing only this pointer uses a recoverable receipt; the pointer is never moved out of place. Interrupted restores cannot be selected as complete data.
- The frontend mounts a global modal above both library and editor. It flushes registered debounced saves before starting, blocks shortcuts/Speed Edit, waits for cancellation rollback, and disables cancellation once publication/restart begins. Settings show the current path, size, restore action, and retained old data.
- Cleanup requires the new process to report frontend-ready. Keep disables automatic cleanup without deleting data; Delete accepts no frontend paths and revalidates the pointer, original marker UUID, links/reparse points and active-root overlap. Replacing an old directory with another marked dataset never grants permission to delete the replacement. An offline or partly cleaned historical root does not prevent healthy active data from starting.
- Desktop writer permits prevent new saves/imports/export/AI work from entering while migration is frozen. Existing work must finish first. A process-shared file lock also covers headless exports; migration and cleanup require exclusive admission. Its zero-length `.<identifier>.data-use.lock` file is a sibling of the fixed pointer directory, so deleting old default data never unlinks a live lock. Missing custom roots produce errors rather than falling back to default storage.
- LUT reads fall back by filename into the current `luts` directory when their original absolute path is missing, including thumbnail rendering. `.rrdata` and preset metadata are not rewritten. `save_temp_file` uses the application cache's `tmp` directory; GUI startup clears it.
- `registerDataFlusher` and native `register_flush_hook` provide the future history-save barrier. No history file format or history persistence is introduced.
- Android retains its existing directory and temporary-file behavior; desktop-only modules and calls are compile-time/platform guarded.

## Native override preflight

Both Windows x86-64 and macOS ARM64 built and launched the complete native app with a temporary debug-only override. Only generated images and dedicated test folders were used. The temporary environment-variable hooks and native probe module have been removed from production. `native-probe.rs.txt`, `probe.py` and `check-asset.js` are archived investigation tools; the current production executable intentionally rejects the collector's probe fingerprint check.

The probe assigned fresh per-run macOS WebKit data-store UUIDs and bypassed the shared Immich keyring, so testing did not reuse a normal user profile. This is an explicit instrumentation difference. Production WKWebView remains system-managed as allowed by PLAN §6.10.

| Observation | Windows | macOS |
| --- | --- | --- |
| Native config/data/local-data/cache/log paths resolve under override | Confirmed | Confirmed |
| Native logger writes under override | Confirmed | Confirmed |
| Generated 32×24 JPEG loads through asset protocol in an ASCII root | Confirmed | Confirmed |
| Same asset under Chinese + space + `[]` root after literal-scope fix | Confirmed | Confirmed |
| Real generated image decoded/rendered by native WGPU | Vulkan, AMD RX 9060 XT | Metal, Apple M5 |
| Real library thumbnails and editor Filmstrip in special-character root | Two 480×360 thumbnails loaded; editor crop preview 640×480 | Library continuation/thumbnail workers observed; visual Filmstrip acceptance incomplete |
| Independent viewer open/close | Confirmed | Not completed |
| Normal exit and full final evidence collection | Confirmed | Earlier controls closed normally; last library run could not be collected after connectivity loss |

The special-character test found an asset-scope glob escaping defect: configuration resolution fed the literal user-selected root into a glob parser, so square brackets changed its meaning. Production now grants the resolved thumbnails directory through Tauri's literal-path `allow_directory` API. Scope remains restricted to direct thumbnail files; the configuration still uses `$APPCACHE/thumbnails/*`. The directory override itself behaved as documented.

Final Windows evidence is in [evidence/windows](evidence/windows). The screenshots are WebView captures; they do not establish native GPU-surface pixel correctness. Mac evidence in [evidence/macos](evidence/macos) preserves the actual bounded SSH outputs obtained before the host became unreachable; it does not pretend that uncollected remote files were downloaded.

### Observed system-drive residue

| Location | Result and limit |
| --- | --- |
| Windows `%APPDATA%/io.github.tursom.RapidRAW` | Metadata snapshot complete; no observed additions, removals or modifications during final isolated probe |
| Windows `%LOCALAPPDATA%/io.github.tursom.RapidRAW` | Same; WebView2 profile was actually observed under the override's `data/EBWebView` |
| Windows `%TEMP%` | Root metadata changed; some entries unreadable, so snapshot incomplete and attribution unavailable. **No zero-C-drive-write claim.** |
| Mac normal Application Support, Caches and Logs roots | Complete snapshots in the recorded control showed no observed changes |
| Mac normal WebKit/HTTPStorages identifier roots | Recorded control showed no observed changes; this does not exhaust all OS-managed WebKit paths |
| Mac probe WebKit data | Observed under `~/Library/WebKit/io.github.tursom.RapidRAW.storage-probe/WebsiteDataStore/<per-run UUID>`; allowed system-managed exception |
| Fixed production pointer and zero-length data-use lock | Intentionally remain in OS config storage; the lock also excludes concurrent headless exports |

Snapshots observe concurrent machine activity; they are not process-level write attribution. Build/download temporary files are separate from application runtime residue.

## Reproducible checks

The lightweight core harness includes the **production** filesystem module and runs its temporary-directory tests without compiling the full desktop app:

```sh
cargo test --manifest-path spike/storage-location/core-tests/Cargo.toml --locked
cargo clippy --manifest-path spike/storage-location/core-tests/Cargo.toml --all-targets -- -D warnings
node spike/storage-location/pending-writes.test.mjs
```

The save-barrier test needs Node with TypeScript type stripping (Node 22.18+ or 24). The harmless module-type warning comes from the existing package configuration.

With the usual native dependencies installed, the integrated tests/checks are:

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib storage_location
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib relocation_tests
cargo check --manifest-path src-tauri/Cargo.toml --locked --lib
npm run build
npm run i18n:runtime-check
```

The browser suites use actual storage components/store, real editing hooks and Speed Edit with a mocked native transport. **19 UI cases and 18 save/recovery regressions passed.** Their final JSON results, logs, source-input hashes, screenshots and driver snapshots are archived in [evidence/local](evidence/local); the local working drivers are under the already-ignored `checks/` directory. Archived browser inputs contain machine-local paths and require adapting those paths plus Playwright installation when replayed on another machine. They cover first-choice rules, 12 busy-field variants, pre-idle saves, failed-save retries, cancellation, attached progress recovery, cleanup, keyboard isolation, focus, small windows, all 17 language resolutions, and Android zero calls. These are not evidence of native copy or restart.

The production Linux storage/LUT tests passed 57 + 1 cases before a workspace cache cleanup removed the original external logs and build output. The 55-case production filesystem/process-lock harness was then rerun and its raw log is archived here. Windows final native build/migration logs and both browser suites were collected again. This distinction preserves the actual evidence boundary.

Current baseline TypeScript checking reports 57 existing diagnostics. New storage components have no diagnostics and pass scoped ESLint. Modified existing frontend files retain their baseline diagnostics. Whole-project strict Clippy also has pre-existing `needless_range_loop` findings in `focus_stacking.rs`; do not describe the whole repository as lint-clean.

## Final Windows migration verification

The final native debug build used Rust 1.98.1 and the isolated identifier `io.github.tursom.RapidRAW.storage-test75`. Executable SHA-256: `cac9c2a47fc69131986b03c6583487ef8832e66abef9de358aa822361d57d0ce`. The test identifier is the only Tauri configuration override.

[Native results](evidence/windows/migration/evidence/result.json) record the complete sequence: copy default to custom → new PID after restart → verify synthetic settings/preset/LUT/model sentinel hashes → Keep → explicit Delete of old defaults → copy back into pointer-only default → another new PID → Keep → explicit Delete of the marked custom root → normal exit. Existing-target overwrite and UI button clicks are not inferred from this command-driven test.

[Headless missing-root result](evidence/windows/migration/evidence/headless-missing.json) confirms exit **2**, an error on stderr, no missing-root recreation, no export file, unchanged default data, and restoration of the test pointer. [Cleanup](evidence/windows/migration/evidence/environment-cleanup.json) confirms zero owned test applications, removal of 16 owned scheduled tasks, and preservation of generated data on E: after moving the isolated test roots off C:. The isolated test lock was removed after all processes exited. Normal RapidRAW data was not moved or deleted.

The native build log, build driver and mutation-test drivers are archived alongside these results. The [source check](evidence/windows/migration/evidence/native-source-verification.json) matched 104 native/frontend-build input files against the tested tree. All datasets were generated and owned by this test.

The production filesystem/process-lock harness also passed **51 cases on Windows** and **55 on Linux** (platform-conditional cases differ). [Windows core evidence](evidence/windows/core) includes the isolated lockfile resolved against that machine's existing offline vendor snapshot; the application's Cargo.lock was not changed for these tests. The Android compatibility review ran 26 extracted-function comparisons against HEAD/pre-fix behavior; [its report](evidence/local/android-compatibility.md) states the host-stub limitations and does not claim a native Android build.

## Remaining native acceptance

- Complete the final Mac build and real copy/restart/retain/delete/restore/missing-root checks after reconnecting `192.168.0.50`; also finish library/Filmstrip/viewer collection. The last owned Mac process/profile cleanup cannot be confirmed while that host is unreachable.
- Actual disk unplug/replug, space exhaustion, Windows antivirus/file locks, native Retry/Choose/Exit and folder-chooser clicks, existing-data selection, cancellation under large native copy, and human interaction remain distinct from simulated temporary-FS/browser tests.
- Web-image/history migration is intentionally deferred to tasks 8/10.

Only disposable test roots may be deleted during these checks. Never substitute normal RapidRAW user directories for the isolated test identifier.

Archived text evidence uses LF line endings and trims trailing whitespace for Git. Recorded input/binary hash values are preserved; they refer to the files actually tested on each machine.
