"""Task 7.5 Windows native GUI migration verification. PREPARED ONLY; not auto-run.

Run in an Interactive scheduled task AFTER the parent approves the isolated build:
  python windows-migration-driver.py --build-ready --parent-approved \
      --expected-sha256 <SHA256 of target/debug/RapidRAW.exe>

Requires websocket-client in that Windows Python. No SSH, builds, production data,
keyring APIs, forced process termination, or production configuration edits.
Evidence remains on disk. This driver deliberately refuses to resume a partial run.
"""

import argparse
import base64
import ctypes
import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import shutil
import stat
import subprocess
import sys
import time
import traceback
import urllib.request
import uuid


ROOT = Path(r"E:\projects\tbt\rapidraw-task75-cb6d75eb6f")
IDENTIFIER = "io.github.tursom.RapidRAW.storage-test75"
MARKER = ".task75-synthetic-owner.json"
PORT = 9775


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def save(path, value):
    # Evidence only; all callers pass an already owned path.
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2), encoding="utf-8")
    temporary.replace(path)


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def canonical(path):
    return os.path.normcase(os.path.abspath(str(path)))


def same(a, b):
    return canonical(a) == canonical(b)


def no_links(path):
    for part in [path, *path.parents]:
        if part.exists() or part.is_symlink():
            info = part.lstat()
            require(not (getattr(info, "st_file_attributes", 0) & 0x400)
                    and not stat.S_ISLNK(info.st_mode), f"Link/reparse point refused: {part}")


def inventory(root):
    no_links(root)
    result = {}
    if not root.exists():
        return result
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in dirs + files:
            path = Path(directory) / name
            no_links(path)
            if path.is_file():
                # WebView/log files can be locked and change while the GUI runs.
                relative = path.relative_to(root).as_posix()
                if relative.split("/")[0].lower() in {"ebwebview", "logs", "caches"}:
                    continue
                result[relative] = {"bytes": path.stat().st_size, "sha256": sha(path)}
    return result


def powershell(code):
    encoded = base64.b64encode(("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $ErrorActionPreference='Stop'; " + code).encode("utf-16le")).decode()
    return subprocess.check_output(["powershell.exe", "-NoProfile", "-EncodedCommand", encoded],
                                   text=True, encoding="utf-8", timeout=25).strip()


def processes():
    data = json.loads(powershell("ConvertTo-Json -Compress -InputObject @(Get-CimInstance Win32_Process | "
                               "Select-Object ProcessId,ParentProcessId,ExecutablePath,CommandLine)"))
    return {int(p["ProcessId"]): p for p in data}


def owned_debug_port(port, pid):
    # Same listener-to-parent binding as windows-runtime-driver.py; do not attach
    # based merely on a page title or an open debugging port.
    data = json.loads(powershell(
        f"$p=(Get-NetTCPConnection -LocalPort {port} -State Listen -ErrorAction Stop|"
        "Select-Object -First 1).OwningProcess; $a=@(); "
        "for($i=0;$i -lt 16 -and $p -gt 0;$i++){$a+=[int]$p; "
        "$p=(Get-CimInstance Win32_Process -Filter ('ProcessId='+$p)).ParentProcessId}; "
        "ConvertTo-Json -Compress -InputObject $a"))
    require(pid in data, f"Debug listener does not belong to owned PID {pid}: {data}")
    return data


class CDP:
    def __init__(self, url):
        import websocket
        self.socket = websocket.create_connection(url, timeout=15, origin="http://localhost")
        self.index = 0

    def call(self, method, params=None):
        self.index += 1
        self.socket.send(json.dumps({"id": self.index, "method": method, "params": params or {}}))
        while True:
            data = json.loads(self.socket.recv())
            if data.get("id") == self.index:
                require("error" not in data, str(data))
                return data.get("result", {})

    def evaluate(self, expression):
        data = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True,
                                              "awaitPromise": True})
        require("exceptionDetails" not in data, str(data))
        return data.get("result", {}).get("value")

    def invoke(self, command, arguments=None):
        return self.evaluate("window.__TAURI_INTERNALS__.invoke(" + json.dumps(command) + "," +
                             json.dumps(arguments or {}) + ")")

    def begin(self, command, arguments=None):
        # Return immediately: start may destroy this WebView before its promise resolves.
        return self.evaluate("(() => {window.__task75Async={state:'pending'}; "
                             "window.__TAURI_INTERNALS__.invoke(" + json.dumps(command) + "," +
                             json.dumps(arguments or {}) + ").then(value=>window.__task75Async="
                             "{state:'resolved',value},error=>window.__task75Async="
                             "{state:'rejected',error:String(error)}); return true;})()")


class Driver:
    def __init__(self, args):
        self.args = args
        self.exe = ROOT / "target/debug/RapidRAW.exe"
        self.fixture = ROOT / "task75-synthetic-fixture-final2"
        self.output = self.fixture / "evidence"
        self.defaults = list(dict.fromkeys([
            Path(os.environ["APPDATA"]) / IDENTIFIER,
            Path(os.environ["LOCALAPPDATA"]) / IDENTIFIER,
        ]))
        self.default = self.defaults[0]
        self.owner = {"kind": "task75-generated-only", "identifier": IDENTIFIER,
                      "runId": str(uuid.uuid4()), "root": str(ROOT), "createdAt": now()}
        self.result = {"status": "running", "owner": self.owner, "steps": [], "attachments": [],
                       "optional": {"cancellation": "not requested", "headlessMissing": "not implemented"}}
        self.pid = None
        self.cdp = None
        self.known = set()
        self.expected = {}
        self.preflight_complete = False

    def record(self, stage, **values):
        self.result["steps"].append({"stage": stage, "at": now(), **values})
        save(self.output / "result.json", self.result)

    def owned(self, root):
        no_links(root)
        marker = root / MARKER
        require(marker.is_file(), f"Missing synthetic ownership marker: {root}")
        require(json.loads(marker.read_text(encoding="utf-8")) == self.owner,
                f"Foreign ownership marker: {root}")

    def preflight(self):
        no_links(ROOT)
        no_links(self.exe)
        require(self.exe.is_file(), f"Build not ready: {self.exe}")
        actual = sha(self.exe)
        require(actual.lower() == self.args.expected_sha256.lower(), "Binary SHA256 differs from parent approval")
        # The exact approved executable must embed the isolated identifier.
        binary = self.exe.read_bytes()
        require(IDENTIFIER.encode() in binary or IDENTIFIER.encode("utf-16le") in binary,
                "Approved binary does not contain isolated identifier; refuse to launch")
        require(not os.environ.get("WEBVIEW2_USER_DATA_FOLDER"), "Inherited WebView profile override refused")
        resource_sources = [ROOT / "source/src-tauri" / name for name in ("resources", "lensfun_db")]
        for path in resource_sources:
            require(path.is_dir(), f"Missing native runtime resources: {path}")
            inventory(path)  # Refuse reparse points before copytree can follow them.
        session = ctypes.c_uint()
        ctypes.windll.kernel32.ProcessIdToSessionId(os.getpid(), ctypes.byref(session))
        require(session.value != 0 and session.value == ctypes.windll.kernel32.WTSGetActiveConsoleSessionId(),
                "Run this driver as an Interactive task in the active desktop session")
        for path in [self.fixture, *self.defaults]:
            no_links(path)
            if path.exists():
                marker = path / MARKER
                require(marker.is_file(), f"Existing unowned isolated directory refused: {path}")
                owner = json.loads(marker.read_text(encoding="utf-8"))
                require(owner.get("identifier") == IDENTIFIER and owner.get("kind") == self.owner["kind"]
                        and owner.get("root") == str(ROOT), f"Foreign marker: {path}")
                raise RuntimeError(f"Prior owned run exists; preserve its evidence and review manually: {path}")
        for process in processes().values():
            path = process.get("ExecutablePath") or ""
            require(not path or not same(path, self.exe), "Isolated executable already running")
            # Single-instance state is identifier-scoped; another build of this same ID is unsafe too.
            require(IDENTIFIER not in (process.get("CommandLine") or ""), "An isolated-ID command is already running")
        with socket.socket() as check:
            check.bind(("127.0.0.1", PORT))
        self.fixture.mkdir()
        save(self.fixture / MARKER, self.owner)
        self.output.mkdir()
        for path in self.defaults:
            path.mkdir()
            save(path / MARKER, self.owner)
        self.result.update({"binary": str(self.exe), "binarySha256": actual,
                            "defaultRoots": list(map(str, self.defaults)), "desktopSession": session.value})
        save(self.output / "owner.json", self.owner)
        runtime = self.fixture / "runtime"
        runtime.mkdir()
        shutil.copy2(self.exe, runtime / "RapidRAW.exe")
        for source in resource_sources:
            shutil.copytree(source, runtime / source.name)
        self.exe = runtime / "RapidRAW.exe"
        require(sha(self.exe) == actual, "Staged native binary hash differs")
        self.result["runtimeExecutable"] = str(self.exe)
        self.preflight_complete = True
        self.record("preflight")

    def seed(self):
        source = ROOT / "运行 [storage-scope-fix-05]/data/settings.json"
        if self.args.seed_settings:
            source = Path(self.args.seed_settings)
        no_links(source)
        require(source.is_file() and ROOT in source.parents
                and source.name == "settings.json" and source.parent.name == "data"
                and source.parent.parent.name.startswith("运行 [storage-"),
                "Seed must be the probe's synthetic settings.json inside the dedicated root")
        settings = json.loads(source.read_text(encoding="utf-8-sig"))
        # Drop all remembered folders, albums, external programs, export paths and connectors.
        # Retain only a small appearance/performance allowlist from the generated probe.
        safe_keys = {"theme", "language", "editorPreviewResolution", "smallThumbnailResolution",
                     "mediumThumbnailResolution", "thumbnailSize", "thumbnailAspectRatio"}
        settings = {key: value for key, value in settings.items() if key in safe_keys}
        library = self.fixture / "empty-library"
        library.mkdir()
        settings.update({"lastRootPath": str(library), "rootFolders": [str(library)],
                         "pinnedFolders": [], "lastFolderState": None, "enableAiTagging": False,
                         "aiConnectorAddress": None})
        save(self.default / "settings.json", settings)
        files = {
            "task75-sentinels/settings-sentinel.json": json.dumps({"owner": self.owner, "value": "settings retained"}).encode(),
            "presets/task75-owned.synthetic-fixture": b"synthetic preset bytes; intentionally not a loadable preset\n",
            "luts/task75-owned.synthetic-fixture": b"synthetic LUT bytes; intentionally not a loadable LUT\n",
            "models/task75-owned.synthetic-fixture": b"fake model bytes; never passed to an AI loader\n",
        }
        for name, content in files.items():
            path = self.default / name
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(content)
            self.expected[name] = {"bytes": len(content), "sha256": sha(path)}
        self.expected[MARKER] = {"bytes": (self.default / MARKER).stat().st_size, "sha256": sha(self.default / MARKER)}
        save(self.output / "sentinel-manifest.json", self.expected)
        save(self.output / "seed-manifest.json", {"source": str(source), "sourceSha256": sha(source),
                                                 "sanitizedSettings": settings, "files": inventory(self.default)})
        self.record("seed-generated-fixture")

    def verify(self, root):
        self.owned(root)
        for name, expected in self.expected.items():
            path = root / name
            require(path.is_file() and sha(path) == expected["sha256"], f"Sentinel mismatch: {path}")
        settings = json.loads((root / "settings.json").read_text(encoding="utf-8-sig"))
        require(same(settings.get("lastRootPath") or "", self.fixture / "empty-library"),
                "Synthetic settings were not preserved")

    def current_processes(self):
        return {pid: value for pid, value in processes().items()
                if value.get("ExecutablePath") and same(value["ExecutablePath"], self.exe)}

    def attach(self, old_pid=None):
        deadline = time.monotonic() + 120
        last_error = None
        while time.monotonic() < deadline:
            try:
                active = self.current_processes()
                candidates = [pid for pid in active if pid != old_pid]
                require(len(candidates) == 1, f"Expected one replacement app: {list(active)}")
                pid = candidates[0]
                if old_pid is not None:
                    require(old_pid not in active, "Old app has not exited")
                    require(pid not in self.known or pid == self.pid,
                            "Replacement PID belongs to an earlier process")
                ancestry = owned_debug_port(PORT, pid)
                # Exact generated executable + bound listener are sufficient ownership
                # to request a normal close if later readiness assertions fail.
                self.pid = pid
                self.known.add(pid)
                with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/json/list", timeout=2) as response:
                    targets = json.load(response)
                pages = [p for p in targets if p.get("type") == "page" and p.get("webSocketDebuggerUrl")
                         and not p.get("url", "").startswith("devtools:")]
                require(len(pages) == 1, f"Ambiguous WebView targets: {pages}")
                cdp = CDP(pages[0]["webSocketDebuggerUrl"])
                try:
                    require(cdp.evaluate("!!window.__TAURI_INTERNALS__ && !!document.body"), "Frontend not loaded")
                    require(cdp.invoke("plugin:app|identifier") == IDENTIFIER,
                            "Connected native app has the wrong compiled identifier")
                    # Explicit native readiness, even if the frontend has already sent this.
                    ready = cdp.invoke("frontend_ready")
                    info = cdp.invoke("storage_location_info")
                    require(info.get("firstRunParent") is None, "Unexpected native first-run prompt")
                except Exception:
                    cdp.socket.close()
                    raise
                self.pid, self.cdp = pid, cdp
                self.known.add(pid)
                self.result["attachments"].append({"pid": pid, "previousPid": old_pid,
                                                   "listenerAncestry": ancestry, "target": pages[0],
                                                   "frontendReady": ready, "info": info, "at": now()})
                self.record("attached-new-native-process", pid=pid)
                return info
            except Exception as error:
                last_error = str(error)
                time.sleep(.5)
        raise RuntimeError(f"Replacement attachment timeout: {last_error}")

    def launch(self):
        require(sha(self.exe) == self.args.expected_sha256.lower(), "Binary changed before launch")
        env = os.environ.copy()
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = (
            f"--remote-debugging-port={PORT} --remote-allow-origins=http://localhost")
        with (self.output / "app-stdout.log").open("xb") as log:
            child = subprocess.Popen([str(self.exe)], cwd=self.exe.parent, env=env,
                                     stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        self.pid = child.pid
        self.known.add(child.pid)
        info = self.attach()
        require(self.pid == child.pid, "Initial attachment PID differs from launched PID")
        require(not info["custom"] and same(info["currentPath"], self.default), "Wrong initial default root")
        return info

    def migrate(self, stage, folder=None, restore=False):
        before = self.cdp.invoke("storage_location_info")
        self.verify(Path(before["currentPath"]))
        plan = self.cdp.invoke("storage_location_prepare", {"folder": str(folder) if folder else None,
                                                            "restoreDefault": restore})
        expected_target = self.default if restore else folder / "RapidRAW Data"
        require(same(plan["to"], expected_target) and same(plan["from"], before["currentPath"]),
                f"Backend prepared an unexpected location: {plan}")
        require(not plan["existing"] and not plan["firstRun"], "Expected a real non-first-run COPY plan")
        self.record(stage + "-prepared", plan=plan, sourceManifest=inventory(Path(plan["from"])))
        old = self.pid
        self.cdp.begin("storage_location_start", {"id": plan["id"]})
        self.cdp.socket.close()
        self.cdp = None
        info = self.attach(old)
        require(same(info["currentPath"], expected_target) and info["custom"] == (not restore),
                f"Wrong location after restart: {info}")
        pending = info.get("pendingCleanup")
        require(pending and pending["ask"] and not pending.get("automatic", False),
                f"Replacement must report pending cleanup consent: {info}")
        self.verify(expected_target)
        self.record(stage + "-restarted", info=info, targetManifest=inventory(expected_target))
        return info

    def cleanup(self, stage, delete, allowed):
        info = self.cdp.invoke("storage_location_info")
        pending = info.get("pendingCleanup")
        require(pending is not None, "Cleanup metadata disappeared")
        paths = [Path(p) for p in pending["paths"]]
        require({canonical(p) for p in paths} == {canonical(p) for p in allowed},
                f"Cleanup paths differ from explicitly owned roots: {paths}")
        snapshots = {}
        for root in paths:
            if root.exists():
                self.owned(root)
            snapshots[str(root)] = inventory(root)
        active = Path(info["currentPath"])
        self.verify(active)
        value = self.cdp.invoke("storage_location_cleanup", {"delete": delete})
        if delete:
            require(value.get("pendingCleanup") is None, "Delete did not clear pending cleanup")
            for root in paths:
                if same(root, self.default):
                    require(root.exists() and {p.name for p in root.iterdir()} == {"data-location.json"},
                            "Old default must retain ONLY the fixed pointer")
                else:
                    require(not root.exists(), f"Old owned root survived cleanup: {root}")
        else:
            require(value.get("pendingCleanup") and not value["pendingCleanup"]["ask"]
                    and not value["pendingCleanup"].get("automatic", False), "Keep did not dismiss consent")
            for root in paths:
                previous = dict(snapshots[str(root)])
                current = inventory(root)
                # Keep intentionally rewrites this fixed pointer in the old default root.
                if same(root, self.default):
                    previous.pop("data-location.json", None)
                    current.pop("data-location.json", None)
                require(current == previous, f"Keep changed old synthetic data: {root}")
        self.verify(active)
        self.record(stage, delete=delete, before=info, after=value, oldManifests=snapshots)

    def close(self):
        if self.pid is None:
            return
        active = self.current_processes()
        if not active:
            return
        require(len(active) == 1 and self.pid in active and self.pid in self.known,
                "Refusing to close an app not attached and owned by this run")
        method = "Tauri process exit"
        if self.cdp is not None:
            owned_debug_port(PORT, self.pid)
            # Fire-and-forget normal Tauri exit; shutdown can disconnect before replying.
            try:
                self.cdp.begin("plugin:process|exit", {"code": 0})
            except Exception:
                pass
            finally:
                self.cdp.socket.close()
                self.cdp = None
        else:
            # Readiness can fail before CDP attachment. WM_CLOSE is a normal GUI
            # close request, and is sent only to windows of the exact owned PID.
            method = "WM_CLOSE of owned PID"
            user = ctypes.windll.user32
            user.PostMessageW.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_size_t, ctypes.c_ssize_t]
            callback_type = ctypes.WINFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
            def visit(hwnd, unused):
                owner = ctypes.c_uint()
                user.GetWindowThreadProcessId(ctypes.c_void_p(hwnd), ctypes.byref(owner))
                if owner.value == self.pid:
                    user.PostMessageW(ctypes.c_void_p(hwnd), 0x0010, 0, 0)
                return True
            callback = callback_type(visit)
            user.EnumWindows(callback, None)
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            if not self.current_processes():
                self.record("normal-exit", pid=self.pid, method=method)
                return
            time.sleep(.5)
        raise RuntimeError("Owned app did not exit normally; no forced termination attempted")

    def run(self):
        try:
            self.preflight()
            self.seed()
            self.launch()
            custom_parent = self.fixture / "custom-destination"
            custom_parent.mkdir()
            custom = custom_parent / "RapidRAW Data"
            self.migrate("default-to-custom-copy", custom_parent)
            self.cleanup("retain-old-defaults", False, self.defaults)
            self.cleanup("delete-owned-old-defaults", True, self.defaults)
            # The pointer-only default must remain unmodified until native restore.
            self.migrate("custom-to-default-copy", restore=True)
            self.cleanup("retain-old-custom", False, [custom])
            self.cleanup("delete-owned-old-custom", True, [custom])
            self.close()
            self.verify(self.default)
            save(self.output / "final-default-manifest.json", inventory(self.default))
            self.result["status"] = "passed"
        except Exception:
            self.result["status"] = "failed"
            self.result["error"] = traceback.format_exc()
        finally:
            if self.pid is not None and self.preflight_complete:
                try:
                    self.close()
                except Exception:
                    self.result["normalExitError"] = traceback.format_exc()
                    self.result["status"] = "failed"
            self.result["finishedAt"] = now()
            if self.preflight_complete:
                save(self.output / "result.json", self.result)
            print(json.dumps(self.result, ensure_ascii=False, indent=2))
        return 0 if self.result["status"] == "passed" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-ready", action="store_true")
    parser.add_argument("--parent-approved", action="store_true")
    parser.add_argument("--expected-sha256", required=True)
    parser.add_argument("--seed-settings", help="Only a probe output below the dedicated task root")
    args = parser.parse_args()
    require(os.name == "nt", "Windows native driver only; no remote execution from this script")
    require(args.build_ready and args.parent_approved, "Wait for the parent's build-ready/run authorization")
    require(len(args.expected_sha256) == 64 and all(c in "0123456789abcdefABCDEF" for c in args.expected_sha256),
            "Expected SHA256 must be 64 hexadecimal characters")
    return Driver(args).run()


if __name__ == "__main__":
    sys.exit(main())
