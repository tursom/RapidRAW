# Task 7.5 Android compatibility review

Result: restored the reviewed Android behavior to HEAD in the three owned files. Desktop admission, failure propagation, queue locking, retry handling, and journal semantics remain unchanged from the working-tree snapshot taken at review entry.

Production scope: `src-tauri/src/ai_denoise.rs`, `src-tauri/src/tagging.rs`, and `src-tauri/src/ai_jobs.rs` only. No commits, remote operations, full application rebuilds, or edits to other production files. Report and reproducible local verification artifacts are under ignored `checks/storage-location-native/` paths in this repository.

## Corrections

| File / path | Android behavior restored | Desktop behavior retained |
| --- | --- | --- |
| `ai_denoise::initialize_cache_dir` | Ignore `create_dir_all` failure and still assign the cache directory, as HEAD did. | Write admission, non-recursive directory creation, and logged early return on initialization failure. |
| `ai_denoise::denoise_into_cache` | Log persistence errors, insert the entry into memory, increment the epoch, and return success. | Propagate persistence errors before memory insertion or epoch advancement. |
| `tagging::add_tag_for_paths` / `remove_tag_for_paths` | Original small parallel `for_each` loops: log each failure, visit the remaining paths, and return `Ok(())`. | Admission and parallel `try_for_each` error propagation. |
| Background indexing | Ignore failed tag generation/sidecar updates; image-loading failure keeps HEAD's stderr log. The three newly added `indexing-error` emissions are desktop-only. | All three new failure events remain enabled. The pre-existing directory-read `indexing-error` event remains enabled on both platforms. |
| `tagging::retain_tags_under` | Skip failed sidecar updates, continue walking, count/sync only successful updates. This additional unconditional regression was found during full-diff review. | Stop and return the formatted sidecar-write error. |
| `ai_jobs::start_worker` | Original startup initialization: missing app-data path still reaches worker creation; failed recursive mkdir is ignored; journal initialization is still attempted. This additional unconditional regression was found during full-diff review. | Existing admission/root checks and logged early return remain intact. |
| `ai_jobs::finish_path`, absent pending path | Emit status and return without the newly added journal write. | Keep the newly added persist call for admission release. |
| Queue pause/resume/discard/retry commands | Original HEAD functions, including unit return types, discard's interrupt-before-lock order, and retry's drain-lock lifetime/re-enqueue sequence. | Existing `Result<(), String>` functions and admission/locking/retry semantics remain intact. |
| `ai_jobs::queue_ai_jobs` | Blocking closure calls `enqueue`, returns unit, and maps the join error into the original `Result<(), String>`. | Blocking closure calls `try_enqueue`; both join and enqueue failures still propagate. |

The platform cfg attributes precede `#[tauri::command]` on split commands, so platform selection happens before command macro expansion. Only the four small command functions have platform-specific copies; no module duplication or broad refactor was introduced.

## Full three-file diff review

Reviewed both the complete HEAD-to-working-tree diffs and the review-entry-to-final diffs.

- Denoise: every new storage admission, guard capture, generation parameter/argument, and guard error event is desktop-only. Android cache-limit eviction still calls the same function with the same inputs. Android's LRU `may_touch` value is always true, preserving the original timestamp-write attempt. Cache clearing and actual disk serialization keep HEAD behavior on Android.
- Tagging: all new write admissions are desktop-only. The directory-read indexing error predates this work and is intentionally preserved. New per-image error events are desktop-only. Bulk operations and recursive clearing now preserve HEAD's failure policy on Android.
- Queue: the guard field and its resource-bearing logic are desktop-only. On Android, the shared `admit()` helper always returns `Ok(())`, and `release_admission_if_idle()` has an empty body; their remaining calls neither perform I/O nor acquire locks. Shared enqueue's result wrapper cannot produce an Android admission error and preserves the original queue mutation, event, persistence, and wake order. `persist(&mut self)` serializes the same journal under the same conditions as HEAD; its final Android admission-release call is inert. The worker's extra tuple element is unit on Android and does not alter lock lifetime, scheduling decisions, processing, or finish order. Command return values and discard/retry lock ordering use original Android branches.
- No additional unconditional behavioral changes remain in the reviewed diff. Benign shared scaffolding described above remains to avoid duplicating queue algorithms or worker loops.

## Verification

Scoped formatting and whitespace checks passed:

```sh
rustfmt --edition 2024 --check src-tauri/src/ai_denoise.rs src-tauri/src/tagging.rs src-tauri/src/ai_jobs.rs
git diff --check -- src-tauri/src/ai_denoise.rs src-tauri/src/tagging.rs src-tauri/src/ai_jobs.rs
```

Dependency-free extracted-source harness:

```sh
python3 checks/storage-location-native/android-review-harness.py
```

| Source version | Selected behavior | Result |
| --- | --- | --- |
| HEAD | Android cfg | 7 passed |
| Final owned files | Android cfg | 7 passed |
| Review-entry working-tree snapshot | Desktop cfg | 6 passed |
| Final owned files | Desktop cfg | 6 passed |

All 26 test executions passed. The cases exercise:

1. Denoise initialization with an existing file blocking directory creation; disk-write failure and success; cache insertion and epoch behavior.
2. Add/remove tags with one failed path followed by successful paths.
3. Recursive tag clearing with one failed sidecar and two successful sidecars, including successful-update counts and XMP-sync counts.
4. All three new indexing-error paths: loading, generation, and sidecar saving.
5. Worker startup on app-data lookup failure, mkdir/root failure, and a valid directory.
6. Queue pause/resume/discard/retry return types and state changes; missing-path finish persistence; `queue_ai_jobs` return type and filtering/re-enqueue behavior.
7. Android discard while another thread holds the queue lock: interruption advances before acquiring that lock, matching HEAD.

A separate whitespace-normalized signature/body comparison passed for Android `pause_ai_jobs`, `resume_ai_jobs`, `discard_ai_jobs`, and `retry_failed_ai_jobs` against HEAD.

Harness limitations: these are host-compiled extracted production functions/blocks with `target_os="android"` selected explicitly, not a native Android application build. External services, inference, serialization, and the Tauri command attribute are stubbed/stripped. Parallel iteration uses a deterministic sequential adapter to test failure policies. Worker startup replaces actual thread creation with a reached-startup marker. Native Android ABI, Tauri integration, GPU/model execution, and runtime scheduling are not claimed as tested. No main Cargo target was rebuilt. The parent's previously passing native Windows build/test was not rerun.

Artifacts: `android-review-harness.py`, generated sources/binaries/build logs/result logs in `android-review-harness/`, and the initial source/HEAD snapshots in `android-review-baseline/`, all under `checks/storage-location-native/`.

## Final source SHA-256

```text
d0c69db786d7fefbf2c271077ab37946209732e3c8c8fdab7bbed8a17a65bd5b  src-tauri/src/ai_denoise.rs
e689c10657fdb1bf8501aec67a9be40f4b61e6b159a9f49dc8a32774477f3ad9  src-tauri/src/tagging.rs
1f7df95ee245bf9a9539e3b648c19027a8ba7bd5294042e22122295f677671f2  src-tauri/src/ai_jobs.rs
```
