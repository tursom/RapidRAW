#!/usr/bin/env python3
"""Additional native checks against the ALREADY PASSED task75 fixture.

Python 3.9 stdlib only. No prepare/seed/build/SSH mode. Run on the parent-owned
Mac only, with the original private config and unchanged compiled bridge.
Failure preserves all datasets (including the sparse file) for parent review.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import socket
import stat
import subprocess
import sys
import time
import uuid

from macos_harness import (
    ASSET, Control, Driver, IDENTIFIER, MARKER, ROOT, embeds_test_identifier,
    inventory, no_links, now, read_json, require, save, sha,
)

EXPECTED_SHA = "29f78a7ba29235aaffa3494ac81c89ea5ef6975f15897c1786f958cd9d7145ad"
SPARSE_BYTES = 4 * 1024 ** 3


class AdditionalDriver(Driver):
    def __init__(self, args):
        super().__init__(args)
        self.output = self.fixture / "additional-evidence"
        self.primary = self.fixture / "evidence"
        self.b_parent = self.fixture / "existing [generated]"
        self.b = self.b_parent / "RapidRAW Data"
        self.cancel_parent = self.fixture / "cancel [generated]"
        self.cancel_target = self.cancel_parent / "RapidRAW Data"
        self.incoming = self.cancel_parent / "RapidRAW Data.incoming"
        self.pointer = self.default / "data-location.json"
        self.sparse = self.default / "models" / ("task75-additional-" + str(uuid.uuid4()) + ".synthetic-fixture")
        self.result = {
            "status": "running", "startedAt": now(), "steps": [], "attachments": [],
            "instrumentation": "existing test-only injected bridge; actual native storage commands",
            "syntheticDOMInputTrusted": False, "notNativeUIPickerProof": True,
            "additionalUITested": False, "sourceRevisionReportedByParent": "e162d6bb",
            "optional": {"invalidPrepare": "not exercised", "crossProcessBusy": "not exercised"},
        }

    def redact(self, value):
        if isinstance(value, dict):
            return {key: self.redact(item) for key, item in value.items()
                    if key.lower() not in {"token", "authorization", "endpoint"}}
        if isinstance(value, list):
            return [self.redact(item) for item in value]
        if isinstance(value, str):
            return value.replace(self.config.get("token", "INVALID-TOKEN"), "[redacted]")
        return value

    def record(self, stage, **values):
        self.result["steps"].append(self.redact({"at": now(), "stage": stage, **values}))
        save(self.output / "additional-result.json", self.redact(self.result))
        print(stage, flush=True)

    def seed(self):
        raise RuntimeError("Additional checks must never reseed the primary dataset")

    def primary_unchanged(self):
        for name, expected in self.primary_evidence.items():
            require(sha(self.primary / name) == expected, "Primary evidence changed: " + name)

    def preflight(self):
        # Deliberately do NOT call Driver.preflight(): it creates a fresh owner/fixture.
        require(sys.platform == "darwin", "Additional run is Mac native only")
        c = self.config
        require(c.get("version") == 1 and c.get("identifier") == IDENTIFIER, "Wrong config identity")
        require(self.root == ROOT and self.fixture == ROOT / "task75-mac-fixture", "Wrong primary fixture")
        require(self.app == ROOT / "RapidRAW Storage Feature Test.app", "Wrong test bundle")
        require(c.get("port") == 9875 and type(c["port"]) is int, "Expected compiled bridge port 9875")
        require(isinstance(c.get("token"), str) and re.fullmatch(r"[a-f0-9]{64}", c["token"]), "Invalid config token")
        require(c.get("endpoint") == "http://127.0.0.1:9875/" + c["token"], "Compiled bridge endpoint mismatch")
        require(self.args.expected_sha256.lower() == EXPECTED_SHA, "Only the verified parent binary is allowed")
        for path in [self.root, self.fixture, self.primary, self.app, self.output,
                     self.library, self.b_parent, self.cancel_parent, *self.defaults]:
            no_links(path)
        require(self.fixture.is_dir() and self.primary.is_dir(), "Verified primary fixture missing")
        require(not self.output.exists(), "Additional evidence already exists; preserve it, do not retry blindly")
        require(not self.b_parent.exists() and not self.cancel_parent.exists(), "Additional target already exists")
        self.owner = read_json(self.fixture / MARKER)
        require(self.owner.get("kind") == "task75-generated-only" and self.owner.get("identifier") == IDENTIFIER
                and self.owner.get("root") == str(ROOT), "Primary owner mismatch")
        require(uuid.UUID(self.owner["runId"]).int != 0, "Invalid primary run ID")
        require(read_json(self.primary / "owner.json") == self.owner, "Evidence owner mismatch")
        prior = read_json(self.primary / "result.json")
        require(prior.get("status") == "passed" and prior.get("owner") == self.owner, "Primary result did not pass")
        require(prior.get("binarySha256") == EXPECTED_SHA and prior.get("bundleIdentifier") == IDENTIFIER,
                "Primary binary/native identity evidence mismatch")
        attachments = prior.get("attachments", [])
        require(attachments and all(a.get("nativeIdentifier") == IDENTIFIER for a in attachments),
                "Primary native identifier not verified")
        self.expected = read_json(self.primary / "sentinel-manifest.json")
        require(all(isinstance(self.expected.get(k), dict) and self.expected[k] for k in ("data", "library")),
                "Primary known sentinel manifests missing")
        for category in ("data", "library"):
            for name, digest in self.expected[category].items():
                require(not Path(name).is_absolute() and ".." not in Path(name).parts
                        and re.fullmatch(r"[a-f0-9]{64}", digest), "Invalid primary sentinel entry")
        require(ASSET in self.expected["data"] and MARKER in self.expected["data"]
                and MARKER in self.expected["library"], "Incomplete primary known manifest")
        self.primary_evidence = {name: sha(self.primary / name) for name in
                                 ("result.json", "owner.json", "sentinel-manifest.json", "final-default-manifest.json")}
        self.owned(self.fixture)
        self.owned(self.library)
        self.verify_files(self.default)
        p = read_json(self.pointer)
        require(p.get("mode") == "default" and p.get("pendingCleanup") is None, "Default pointer not settled")
        # Cache and Logs were recreated by the primary restore. Do not adopt/mark/seed them.
        for path in self.defaults:
            require(path.is_dir() and path.stat().st_uid == os.getuid(), "Unexpected isolated default root")
        plist_path = self.app / "Contents/Info.plist"
        no_links(plist_path)
        with plist_path.open("rb") as stream:
            info = plistlib.load(stream)
        require(info.get("CFBundleIdentifier") == IDENTIFIER, "Bundle identifier mismatch")
        executable = info.get("CFBundleExecutable")
        require(isinstance(executable, str) and Path(executable).name == executable, "Invalid executable name")
        self.exe = self.app / "Contents/MacOS" / executable
        require(str(self.exe) == prior.get("binary"), "Executable differs from primary evidence")
        require(sha(self.exe) == EXPECTED_SHA and os.access(self.exe, os.X_OK)
                and embeds_test_identifier(self.exe), "Compiled binary identity mismatch")
        require(not self.processes(), "Exact test app must already be closed; no existing app will be stopped")
        for name in os.environ:
            require(not name.startswith(("DYLD_", "TAURI_")), "Inherited runtime override refused: " + name)
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as check:
            check.bind(("127.0.0.1", 9875))
        self.output.mkdir(mode=0o700)
        self.preflight_complete = True
        self.result.update({"owner": self.owner, "binary": str(self.exe), "binarySha256": EXPECTED_SHA,
                            "bundleIdentifier": IDENTIFIER, "primaryEvidenceHashes": self.primary_evidence,
                            "primaryKnownSentinels": self.expected, "port": 9875})
        save(self.output / "owner.json", self.owner)
        driver = self

        class PrivateControl(Control):
            def log(self, event, **values):
                super().log(event, **driver.redact(values))

        self.control = PrivateControl(c, self.output)
        self.control.start()
        self.record("reuse-verified-primary-no-seeding", manifestA=self.payload(self.default))

    def launch(self):
        require(sha(self.exe) == EXPECTED_SHA and not self.processes(), "Executable changed or appeared")
        # Native stdout may include authentication diagnostics. Never capture it in this report.
        self.child = subprocess.Popen([str(self.exe)], cwd=str(self.app.parent), stdin=subprocess.DEVNULL,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=os.environ.copy())
        self.pid = self.child.pid
        self.known.add(self.pid)
        self.assert_active(self.attach(), self.default)

    def assert_active(self, info, root):
        require(Path(info["currentPath"]) == root and info["custom"] == (root != self.default), "Wrong active root")
        require(not info.get("busy"), "Native operation still busy")
        if root == self.default:
            self.verify_files(root)
        else:
            self.verify_b()

    def safe_settings(self, root):
        settings = read_json(root / "settings.json")
        require(settings.get("lastRootPath") == str(self.library) and settings.get("rootFolders") == [str(self.library)],
                "Settings escaped generated library")
        require(not settings.get("enableAiTagging") and not settings.get("aiConnectorAddress"), "AI unexpectedly enabled")
        immich = settings.get("immich") or {}
        require(not immich.get("serverUrl") and not immich.get("server_url"), "Unexpected remote connection")

    def payload(self, root):
        # Hash root data, excluding native volatile caches/logs, pointer, and our 4 GiB sparse file.
        result = {}
        no_links(root)
        for directory, dirs, files in os.walk(root, followlinks=False):
            relative = Path(directory).relative_to(root)
            for name in dirs:
                no_links(Path(directory) / name)
            if relative == Path("."):
                dirs[:] = [name for name in dirs if name not in {"caches", "logs", "EBWebView"}]
            for name in files:
                path = Path(directory) / name
                no_links(path)
                require(stat.S_ISREG(path.stat().st_mode), "Special payload file refused")
                if path == self.sparse or (relative == Path(".") and name == "data-location.json"):
                    continue
                result[path.relative_to(root).as_posix()] = {"bytes": path.stat().st_size, "sha256": sha(path)}
        return result

    def quiescent(self, root):
        deadline, previous, since = time.monotonic() + 60, None, None
        while time.monotonic() < deadline:
            signature = []
            for directory, dirs, files in os.walk(root, followlinks=False):
                relative = Path(directory).relative_to(root)
                for name in dirs:
                    no_links(Path(directory) / name)
                if relative == Path("."):
                    dirs[:] = [name for name in dirs if name not in {"caches", "logs", "EBWebView"}]
                signature.extend((str(relative / name), "directory") for name in dirs)
                for name in files:
                    if relative == Path(".") and name == "data-location.json":
                        continue
                    path = Path(directory) / name
                    no_links(path)
                    st = path.stat()
                    require(stat.S_ISREG(st.st_mode), "Special source file refused")
                    signature.append((str(relative / name), st.st_size, st.st_mtime_ns))
            signature.sort()
            if signature != previous:
                previous, since = signature, time.monotonic()
            elif time.monotonic() - since >= 5:
                self.record("source-quiescent", root=str(root), seconds=5)
                return
            time.sleep(.25)
        raise RuntimeError("Source did not remain quiescent for five seconds")

    def create_b(self):
        self.owned(self.fixture)
        require(not self.b_parent.exists(), "B parent already exists")
        self.b_parent.mkdir(mode=0o700)
        save(self.b_parent / MARKER, self.owner)
        self.b.mkdir(mode=0o700)
        save(self.b / MARKER, self.owner)
        self.b_marker = {"application": "RapidRAW", "version": 1, "id": str(uuid.uuid4())}
        save(self.b / ".rapidraw-data", self.b_marker)
        self.b_sentinel = "task75-B-only.synthetic-fixture"
        with (self.b / self.b_sentinel).open("xb") as stream:
            stream.write(("B-only " + self.b_marker["id"] + "\n").encode())
        self.b_hash = sha(self.b / self.b_sentinel)
        # Independent safe settings; never copy A data/settings wholesale into B.
        save(self.b / "settings.json", {"language": "en", "lastRootPath": str(self.library),
             "rootFolders": [str(self.library)], "pinnedFolders": [], "lastFolderState": None,
             "enableAiTagging": False, "aiConnectorAddress": None, "immich": {"serverUrl": ""}})
        self.verify_b()
        self.record("created-independent-owned-B", marker=self.b_marker, manifestB=self.payload(self.b))

    def verify_b(self):
        self.owned(self.b_parent)
        self.owned(self.b)
        require(read_json(self.b / ".rapidraw-data") == self.b_marker, "B native marker changed")
        require(sha(self.b / self.b_sentinel) == self.b_hash, "B payload changed")
        self.safe_settings(self.b)
        for name in self.expected["data"]:
            if name != MARKER:
                require(not (self.b / name).exists(), "A sentinel copied/merged into B: " + name)
        # Also checks all original generated PNG hashes without requiring A to be active.
        self.verify_files(self.default)

    def pending_exact(self, info, paths, ask):
        pending = info.get("pendingCleanup")
        require(pending and pending.get("ask") is ask and not pending.get("automatic"), "Wrong cleanup consent")
        actual = [Path(path) for path in pending["paths"]]
        require(len(actual) == len(paths) and set(actual) == set(paths), "Unexpected cleanup paths")
        if paths == [self.b]:
            require(pending.get("customMarkers", {}).get(str(self.b)) == self.b_marker["id"],
                    "Pending B marker UUID differs")
        else:
            require(not pending.get("customMarkers"), "Unexpected custom cleanup authority")
        return pending

    def switch_existing(self, restore):
        source, target = (self.b, self.default) if restore else (self.default, self.b)
        self.assert_active(self.call("storage_location_info"), source)
        self.verify_b()
        self.quiescent(source)
        plan = self.call("storage_location_prepare", {"folder": None if restore else str(self.b_parent),
                                                       "restoreDefault": restore})
        require(Path(plan["from"]) == source and Path(plan["to"]) == target, "Wrong existing plan paths")
        require(plan.get("existing") is True and plan.get("firstRun") is False and plan.get("bytes") == 0,
                "Expected explicit existing-data switch, never a copy")
        self.record("restore-A-prepared" if restore else "existing-B-prepared", plan=plan,
                    explicitExistingPlan=True, sourceManifest=self.payload(source), targetManifest=self.payload(target))
        old_pid, old_boot = self.pid, self.boot
        accepted = self.call("storage_location_start", {"id": plan["id"]}, detached=True)
        self.record("existing-switch-start-accepted", accepted=accepted)
        info = self.attach(old_pid, old_boot)
        self.assert_active(info, target)
        self.verify_b()
        require(not (self.default / self.b_sentinel).exists(), "B-only sentinel copied into A")
        self.pending_exact(info, [self.b] if restore else self.defaults, True)
        self.record("restored-A-existing" if restore else "activated-B-existing", info=info,
                    manifestA=self.payload(self.default), manifestB=self.payload(self.b))

    def keep(self, paths, active):
        self.pending_exact(self.call("storage_location_info"), paths, True)
        snapshots = {str(root): self.payload(root) if root in (self.default, self.b) else inventory(root)
                     for root in paths}
        value = self.call("storage_location_cleanup", {"delete": False})
        self.pending_exact(value, paths, False)
        for root in paths:
            after = self.payload(root) if root in (self.default, self.b) else inventory(root)
            require(after == snapshots[str(root)], "KEEP changed retired root bytes: " + str(root))
        self.assert_active(value, active)
        self.record("keep-only-exact-retired-roots", paths=list(map(str, paths)), retainedManifests=snapshots, info=value)

    def delete_b_only(self):
        info = self.call("storage_location_info")
        self.assert_active(info, self.default)
        self.pending_exact(info, [self.b], False)
        self.verify_b()
        self.owned(self.b)
        require(self.b == self.fixture / "existing [generated]" / "RapidRAW Data", "Wrong B deletion path")
        self.record("explicit-delete-B-only-consent", path=str(self.b), marker=self.b_marker,
                    manifestB=self.payload(self.b))
        # The only delete=True in this driver. Native authority must contain EXACTLY B.
        value = self.call("storage_location_cleanup", {"delete": True})
        require(value.get("pendingCleanup") is None and not self.b.exists(), "B-only deletion not complete")
        self.assert_active(value, self.default)
        require(not (self.default / self.b_sentinel).exists(), "B sentinel appeared in A")
        self.record("B-only-native-deletion-verified", info=value, manifestA=self.payload(self.default))

    def terminal(self, command_id):
        with self.control.lock:
            item = self.control.commands.get(command_id)
            require(item is not None, "Unknown detached start token")
            return item.get("terminal")

    def cancellation(self):
        info = self.call("storage_location_info")
        self.assert_active(info, self.default)
        require(info.get("pendingCleanup") is None, "Cancellation requires cleared cleanup history")
        self.quiescent(self.default)
        before = self.payload(self.default)
        no_links(self.pointer)
        pointer_bytes = self.pointer.read_bytes()
        self.owned(self.default)
        self.owned(self.fixture)
        require(not self.cancel_parent.exists(), "Cancellation parent already exists")
        self.cancel_parent.mkdir(mode=0o700)
        save(self.cancel_parent / MARKER, self.owner)
        no_links(self.sparse)
        require(self.sparse.parent.is_dir() and not self.sparse.exists(), "Sparse fixture path not fresh")
        with self.sparse.open("xb") as stream:
            os.fchmod(stream.fileno(), 0o600)
            stream.truncate(SPARSE_BYTES)
            sparse_stat = os.fstat(stream.fileno())
        require(sparse_stat.st_uid == os.getuid() and sparse_stat.st_size == SPARSE_BYTES
                and stat.S_ISREG(sparse_stat.st_mode) and sparse_stat.st_nlink == 1
                and sparse_stat.st_blocks * 512 < 1024 ** 2, "Fixture must be a fresh sparse regular file")
        self.sparse_identity = (sparse_stat.st_dev, sparse_stat.st_ino, sparse_stat.st_uid)
        self.record("created-owned-sparse-cancel-fixture", path=str(self.sparse), bytes=SPARSE_BYTES,
                    identity=list(self.sparse_identity), allocatedBytes=sparse_stat.st_blocks * 512,
                    pointerSha256=hashlib.sha256(pointer_bytes).hexdigest(), sourceManifest=before)
        self.quiescent(self.default)
        require(self.payload(self.default) == before and self.pointer.read_bytes() == pointer_bytes,
                "A changed before cancellation plan")
        self.owned(self.cancel_parent)
        require(not self.cancel_target.exists() and not self.incoming.exists(), "Cancellation destination not fresh")
        plan = self.call("storage_location_prepare", {"folder": str(self.cancel_parent), "restoreDefault": False}, timeout=180)
        require(Path(plan["from"]) == self.default and Path(plan["to"]) == self.cancel_target
                and plan.get("existing") is False and plan.get("firstRun") is False
                and plan["bytes"] >= SPARSE_BYTES, "Wrong real-copy cancellation plan")
        self.record("cancel-copy-prepared", plan=plan)
        old_pid, old_boot = self.pid, self.boot
        accepted = self.call("storage_location_start", {"id": plan["id"]}, detached=True)
        command_id = accepted["commandId"]
        deadline, incoming_owner = time.monotonic() + 180, None
        while time.monotonic() < deadline:
            require(self.terminal(command_id) is None, "Copy terminated before incoming/cancel; preserve all")
            require(self.pointer.read_bytes() == pointer_bytes and not self.cancel_target.exists(),
                    "Copy committed before cancellation; preserve all")
            require(self.pid == old_pid and old_pid in self.processes(), "PID changed before cancellation")
            marker = self.incoming / ".rapidraw-incoming"
            no_links(marker)
            if marker.exists():
                # Native writes this exclusively after cancellation-token reset and copy entry.
                # A just-created JSON can briefly be incomplete; only that case is polled again.
                try:
                    incoming_owner = read_json(marker)
                except json.JSONDecodeError:
                    time.sleep(.1)
                    continue
                require(incoming_owner.get("version") == 1 and incoming_owner.get("application") == "RapidRAW"
                        and incoming_owner.get("source") == str(self.default)
                        and incoming_owner.get("target") == str(self.cancel_target)
                        and incoming_owner.get("source_mode") == "default"
                        and incoming_owner.get("target_mode") == "custom", "Incoming ownership mismatch")
                require(uuid.UUID(incoming_owner["operation"]).int != 0, "Invalid incoming operation UUID")
                require(self.incoming.stat().st_uid == os.getuid(), "Incoming owned by another OS user")
                break
            time.sleep(.1)
        require(incoming_owner is not None, "No owned incoming marker observed; preserve sparse fixture")
        # Do not wait for bridge progress or an ACK-only token-reset race.
        cancelled = self.call("storage_location_cancel", timeout=30)
        self.record("native-cancel-after-owned-incoming", accepted=accepted, incomingOwner=incoming_owner,
                    cancelResponse=cancelled)
        deadline, terminal = time.monotonic() + 180, None
        while time.monotonic() < deadline:
            terminal = self.terminal(command_id)
            if terminal is not None:
                break
            time.sleep(.1)
        require(terminal and terminal.get("state") == "rejected"
                and "cancelled" in str(terminal.get("error", "")).lower(), "Native start did not reject as cancelled")
        require(self.pid == old_pid and self.boot == old_boot and set(self.processes()) == {old_pid},
                "Cancellation changed the owned process")
        self.assert_active(self.call("storage_location_info"), self.default)
        require(self.pointer.read_bytes() == pointer_bytes, "Cancellation changed pointer bytes")
        require(not self.cancel_target.exists() and not self.incoming.exists(), "Cancellation left target/incoming")
        self.verify_files(self.default)
        require(self.payload(self.default) == before, "Cancellation changed A data hashes")
        self.record("native-cancel-rollback-verified", terminal=terminal, pid=old_pid, manifestA=before,
                    pointerSha256=hashlib.sha256(pointer_bytes).hexdigest())
        # Cleanup ONLY our exact exclusive-created sparse file, ONLY after verified rollback.
        self.owned(self.default)
        self.owned(self.cancel_parent)
        self.assert_active(self.call("storage_location_info"), self.default)
        no_links(self.sparse)
        st = self.sparse.lstat()
        require(stat.S_ISREG(st.st_mode) and st.st_size == SPARSE_BYTES and st.st_nlink == 1
                and (st.st_dev, st.st_ino, st.st_uid) == self.sparse_identity
                and st.st_uid == os.getuid(), "Sparse file ownership/type/size changed; preserve it")
        require(self.pointer.read_bytes() == pointer_bytes and not self.cancel_target.exists()
                and not self.incoming.exists(), "Pointer/rollback changed before sparse removal")
        self.sparse.unlink()
        require(self.payload(self.default) == before, "A changed after own sparse removal")
        self.record("removed-only-own-sparse-after-verified-rollback", path=str(self.sparse))

    def run(self):
        try:
            self.preflight()
            self.launch()
            self.create_b()
            self.switch_existing(False)
            self.keep(self.defaults, self.b)
            self.switch_existing(True)
            self.keep([self.b], self.default)
            self.delete_b_only()
            self.cancellation()
            self.close()
            self.verify_files(self.default)
            self.primary_unchanged()
            self.result["finalManifestA"] = self.payload(self.default)
            self.result["status"] = "passed"
        except (Exception, KeyboardInterrupt) as error:
            self.result["status"] = "failed"
            self.result["error"] = self.redact(type(error).__name__ + ": " + str(error))
            self.result["failurePolicy"] = "Preserve all uncertain datasets and sparse fixture; normal close only"
        finally:
            if self.preflight_complete:
                try:
                    self.close()
                    self.primary_unchanged()
                except Exception as error:
                    self.result["status"] = "failed"
                    self.result["normalExitOrEvidenceError"] = self.redact(type(error).__name__ + ": " + str(error))
                self.result["finishedAt"] = now()
                save(self.output / "additional-result.json", self.redact(self.result))
            if self.control:
                self.control.close()
            print(json.dumps(self.redact(self.result), ensure_ascii=False, indent=2))
        return 0 if self.result["status"] == "passed" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(ROOT / "feature-harness-config/config.json"))
    parser.add_argument("--expected-sha256", default=EXPECTED_SHA,
                        help="Must match the already verified compiled executable SHA256")
    args = parser.parse_args()
    require(re.fullmatch(r"[a-fA-F0-9]{64}", args.expected_sha256), "Expected SHA256 must be 64 hex characters")
    return AdditionalDriver(args).run()


if __name__ == "__main__":
    sys.exit(main())
