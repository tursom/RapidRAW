# Task 7.5 status

Selected scope: **data storage location**, rather than PLAN's original stage 8. Branch `task7.5/storage-location`, base `13818add`.

Desktop implementation is complete: startup pointer/marker/recovery; target validation; checked copy/cancel/publication/restart; consent-based cleanup; first Windows choice and settings UI; pending-save barrier; writer and cross-process exclusion; LUT fallback; application-cache temporary files; future history flush hooks. Android retains its legacy paths. Temporary production probe hooks are removed.

Independent review findings were remediated and regression-tested: historical cleanup UUID ownership, inactive cleanup availability, headless process exclusion, pre-idle edit flushing, unchanged failed-save retries, existing-target cancellation acknowledgement, and attached progress recovery.

Final Linux production tests passed **57 storage tests plus one LUT relocation test**; the lightweight production core/process-lock harness was rerun with **55/55 passing** after the build-cache cleanup. Full native check and formatting passed. Clippy completed with two existing `focus_stacking.rs` warnings. Browser checks passed **19 storage UI contracts plus 18 real-hook regressions**; build and i18n passed. TypeScript retains 57 baseline diagnostics; this is not a whole-repository lint-green claim.

Both target platforms built and ran the full temporary override preflight. Windows special-character path library/Filmstrip/viewer passed. Mac directory/log/asset and native render observations passed, but complete Mac Filmstrip/final migration acceptance is pending because `192.168.0.50` became unreachable.

The final Windows isolated-identifier native build passed (Rust 1.98.1, debug custom-protocol). Its real default→custom→default copy/restart/Keep/Delete sequence passed with synthetic sentinel hashes intact; missing custom storage in headless mode returned 2 without recreating the root or changing default data. All owned Windows apps and 16 scheduled tasks were cleaned up; generated test data remains on E:. All native mutation tests use generated data and the isolated `io.github.tursom.RapidRAW.storage-test75` identifier.

See [README.md](README.md) for the evidence, residue inventory, reproducible tests and remaining hardware acceptance. Do not mark all task 7.5 platform acceptance complete until those remaining cases are recorded.
