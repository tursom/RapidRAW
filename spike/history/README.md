# Task 8: desktop history and edit storage

Based on `task7.5/storage-location` at `f298e2bb`. This is the data layer. No React controls, startup navigation or shortcut behavior have been changed. It is not yet a replacement for the gallery UI.

## Storage contract

- `src-tauri/src/edit_store.rs` uses the active data root set in `lib.rs` before desktop workers and headless export. Main edits live in `edits/<source-key>/main.rrdata`, copies next to them as `<id>.rrdata`. The payload format is unchanged. A staged, read-only import can recover adjacent originals and six-hex-digit virtual copies. A marker prevents previously reset edits from being imported again. The transitional gallery also imports existing edits on folder listing, without adding the whole folder to history.
- `history.rs` and `history/{index,imports,validation}.rs` maintain `history/history.json`, `history/thumbs/` and `history/imported/`. Paths inside the application data directory are stored as `@data/...`, including the nested image path, active item and desktop AI queue (`ai_jobs.rs`). Normalized keys use NFC, Windows prefix handling and platform case rules. Virtual copies share a source key but not a thumbnail key.
- The 250 ms debounced atomic writer keeps a write permit until persistence succeeds. The `storage_location.rs` migration hook and normal exit flush pending changes. A malformed index is moved to a `.bak` before returning an empty list. Loading does not probe source files. File checks use a dedicated low-priority worker (`image_preload.rs` thread settings). Focus schedules missing items only if history is already loaded.
- `file_management.rs`, `exif_processing.rs` and `export_processing.rs` route desktop sidecars, protect old files and XMP, sync thumbnail output and update paths. Desktop collage/border output goes through binary import and history. The asset scopes are limited to thumbnails and imported files, with the prior scope retained in `tauri.android.conf.json`. Android does not initialize the store or register history commands.
- Until the UI is retired, backend guards in `tagging.rs`, `immich/mod.rs`, `file_management.rs`, `lib.rs`, `camera_tethering.rs`, `edit_in.rs`, `focus_stacking.rs` and `panorama_stitching.rs` block legacy bulk clearing, Immich sync, physical duplication, capture, outbound external editing and saving merges beside originals. Explicit user-directed file exports, including external-session outputs, retain their existing destination rules.

## Task 9 integration

Call `history_load` for `{version,lastActivePath,items}`. Items carry an absolute `path`, `image`, `sourceMissing`, and optional `thumbnailPath` / `previewPath` for `convertFileSrc`. Call `history_revalidate` after first paint, listen for `history-item-updated`, normal `thumbnail-generated` and `history-error` events. `history_add({paths})` returns matching entries including copies, preserving existing list positions. Use `history_set_active({path})`, `history_remove({paths})` and `history_relocate({old,new})`. `import_image_bytes` accepts a raw IPC body and returns a path to pass to `history_add`; `open_imported_folder` opens the storage folder.

Removal never deletes imported images or edits. They are not cache files and will accumulate. Back up the active data directory as well as photos. External moves do not move the records: automatic matching requires an already missing, uniquely fingerprinted source; use explicit relocation otherwise. Uninstalling with removal of default application data can delete those records; custom locations are separate.

## Review follow-up

- Binary imports and desktop collage output are limited to 128 MiB of encoded image data, 32,768 pixels per edge and 64 million pixels total. Check the raw IPC length before cloning, check base64 length before decoding, then check the actual bytes and decoder dimensions before allocating the output image. Preserve the image crate's allocation budget and still decode the complete image before storing it.
- The history and edit stores use the same rightmost virtual-copy suffix. Unix desktop paths can contain a literal `?vc=` inside a supported image name or a parent directory.
- Validation skips unchanged entries and discards stale snapshots. Missing thumbnails can still retry without dirtying the index, and newly available thumbnails trigger a notification.
- File rename and move check the destination against history before touching the source, including missing entries without sidecars. The history update still checks for conflicts. This preflight is not an atomic transaction with concurrent filesystem or index changes.

## Verification on Linux

From the repository root, using synthetic temporary files only:

```sh
CARGO_PROFILE_DEV_DEBUG=0 cargo test --offline --locked --manifest-path src-tauri/Cargo.toml --lib -j 12
cargo fmt --manifest-path src-tauri/Cargo.toml -p RapidRAW -- --check
CARGO_PROFILE_DEV_DEBUG=0 cargo clippy --offline --locked --manifest-path src-tauri/Cargo.toml --all-targets --all-features -j 12 -- -D warnings -A clippy::needless_range_loop
npm run build
npm run i18n:runtime-check
git diff --check
```

All above passed. 76 Rust tests including 14 edit-store tests, three history tests and the isolated `central_gallery_edits` test. These cover malformed index backup, offline reload, normalization, fingerprint matching, concurrent legacy import, metadata/ratings, virtual copy creation, rename conflicts, source-directory bytes and modification times, PNG byte preservation and deduplication, removal, and thumbnail cache deletion. `history_storage_roundtrip` uses the production 7.5 copy planner and copier, checks copied edits and both thumbnail files and verifies the no-render decision for a changed import timestamp. It uses sentinel thumbnail bytes, not GPU rendering or a real GUI restart.

The review follow-up reran Rust tests (79 passed), rustfmt and diff checks. New cases include oversized PNG headers and byte limits, literal path markers, unchanged and stale validation snapshots, and a missing history destination with no edit record. No new native platform tests were run.

Strict Clippy without the exception failed on the two existing range loops in `focus_stacking.rs` (1917 and 1936). Repository-wide `npm run lint` reported 838 errors and 42 warnings, `npm run format:check` reported 57 files, and `npm run i18n:check` reported translation extraction differences including storage-location strings. No frontend source or locale files were changed. The runtime locale check passed for 17 locales.

## Remaining acceptance

Windows/macOS native builds, real app restart, actual thumbnail display and generation counts after relocation, AI processing and a full folder snapshot on both platforms, Android execution, and installer behavior have not been verified in this pass. Use only disposable copies. In the interim gallery, some guarded actions still have visible controls that will report errors. Existing gallery Delete commands still perform physical deletion; **do not wire them to history**. Task 9 must use `history_remove` for shortcuts and menus, including rejected-image actions. Task 11 removes the remaining gallery and obsolete settings entries. Full device acceptance and CI remain open.
