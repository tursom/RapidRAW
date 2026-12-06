# Final macOS verification

The final task 7.5 implementation (`e162d6bb`) was built and exercised on the restored `192.168.0.50` host: macOS 27.2.1, Apple M5 ARM64, Homebrew Rust 1.99.0. All inputs and generated datasets used the isolated `io.github.tursom.RapidRAW.storage-test75` identifier and the dedicated `/Users/tursom/rapidraw-storage-75.hD0dVQ` root. Normal RapidRAW user data was not used as a fixture.

The earlier override preflight's [completed report](recovered-preflight/report.json) and [native log](recovered-preflight/app-stdout.log) were also recovered after reconnection. They support the preflight observations only; the final feature checks below use the separate isolated test identifier and current production source.

## Build and instrumentation

The native offline debug/custom-protocol build succeeded with the application's locked dependencies. The unmodified frontend build produced executable SHA-256 `9d8753d6954e843f685a1d0b2f54482a21ab7a8ddc7f68f56d03c69c53e43954`. It was used for the headless missing-root check, which returned **2**, left the pointer unchanged, and created neither the unavailable root nor an export or fallback default data.

The [native source verification](final/build/feature-native-source-verification.json) checked **115 inputs**, including all transferred native source/configuration files and production frontend assets. The HTML entry point was checked against its pre-instrumentation backup. The isolated Mac core-test lockfile was resolved against existing offline dependencies and archived separately; the application's Cargo.lock was unchanged. Build logs retain a non-fatal debug linker warning about the size of the unwind section.

WKWebView does not expose the Windows CDP interface. For GUI automation, a second test executable embedded a small inline JavaScript bridge into the HTML entry point. The production Rust and bundled frontend JavaScript/CSS remained unchanged. The test bundle explicitly allowed loopback HTTP in its ATS settings; it was ad-hoc signed. Its executable SHA-256 is `29f78a7ba29235aaffa3494ac81c89ea5ef6975f15897c1786f958cd9d7145ad`. Native application identity, exact executable path/PID, WebView boot UUID and native `frontend_ready` were checked after each restart. The private loopback token and injected token-bearing HTML are deliberately excluded from this evidence.

This is command-driven native verification with synthetic DOM interaction. It does not establish trusted physical input, native folder-picker clicks, or human visual acceptance. The generic bridge/controller source and explicit instrumentation hashes are archived with the final records.

## Native observations

The real default → custom → default copy sequence succeeded, including restoration into a default directory containing only the fixed pointer. Both migrations replaced the process and WebView. Synthetic settings, preset, LUT, model and image sentinel hashes were preserved. Keep retained old data byte-for-byte apart from the fixed pointer; explicit Delete then removed exactly the retired roots while preserving the active dataset and fixed pointer.

The custom root contained Chinese characters, spaces and square brackets. The actual library displayed three decoded thumbnails. The editor loaded its 640×480 crop preview and Filmstrip thumbnails; the independent native viewer opened and closed. Its native query returned `image: null`, so image display in that viewer is unverified. A copied synthetic image also loaded through the unchanged native asset protocol in the current thumbnail directory. That explicit asset probe copied the migrated sentinel into the allowed cache directory; it is not a claim that old thumbnail caches were migrated. Native logs corroborate Metal/Apple M5 and WGPU display updates, but are not GPU-surface screenshot or pixel-correctness evidence.

An independent marked dataset was then selected through an `existing=true`, zero-copy native plan. The original dataset's unique payload was not merged into it. Restoring the retained original used another existing-data plan and a new process. The independent dataset's payload was not copied back. Keep preserved the retired datasets, and the final Delete was authorized solely for the independent dataset's exact path and marker UUID.

Cancellation was exercised with an exclusively created **4 GiB sparse source file**. After the native copy had created a valid operation-owned incoming marker, cancellation made `storage_location_start` reject with `migration cancelled`. The active PID, pointer bytes and original data hashes stayed unchanged; neither the target nor incoming directory remained. Only then did the controller remove its own sparse fixture. This verifies cancellation after native staging began; no claim is made about a measured number of bytes copied before cancellation. Both the main workflow and additional workflow closed normally.

The production filesystem/process-lock harness passed **55 tests** on macOS and strict Clippy passed. These temporary-directory tests complement the GUI native observations; they do not simulate physical disk removal or hard power loss.

## Source-change rollback boundary

A cold-start observation found the third-party Clerk plugin updating `clerk-store` outside the application writer gate. The migration's source-consistency check detected that change and safely rolled back: source sentinel hashes stayed intact, no pointer was written, and neither a published target nor owned incoming directory remained. The application closed normally. No production check was weakened. Subsequent automated migration steps waited for five seconds of stable source metadata before preparing a plan.

Authentication-cache writes are therefore a possible safe-retry condition, including on a long copy if the plugin refreshes its cache. The writer gate should not be described as covering third-party plugin persistence. Only a sanitized structured rollback observation is archived; the unsuccessful attempt's raw logs/profile are not included.

## Evidence limits

Physical unplug/replug, space exhaustion, Windows antivirus/file locks, native recovery/folder-picker clicks and human interaction remain unverified. Android retains the prior paths and has extracted-function checks, without a native Android build. Neither namespace snapshots nor this automation establish zero writes to the system drive; macOS WebKit and other system-managed test profile residue are reported separately.

The [cleanup record](final/task75-mac-fixture/evidence/environment-cleanup.json) confirms zero owned native test apps, removal of the isolated admission lock, and preservation of all final generated data/cache/log roots under the dedicated fixture directory. Six normal-production identifier roots were absent both before and after testing. The isolated test WebKit profile remains system-managed and was preserved. There was no single-instance socket left to remove.

The final records are [copy/restart/Keep/Delete and image observations](final/task75-mac-fixture/evidence/result.json), [existing-data selection and cancellation](final/task75-mac-fixture/additional-evidence/additional-result.json), [headless missing root](final/build/feature-headless-missing.json), [core tests](final/build/feature-core-tests.log), and [strict core Clippy](final/build/feature-core-clippy.log). [Download manifest](final/download-manifest.json) records remote original-byte hashes; archived text is normalized to LF with trailing whitespace removed, matching the rest of this evidence tree.
