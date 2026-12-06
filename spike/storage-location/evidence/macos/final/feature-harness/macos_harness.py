#!/usr/bin/env python3
"""Task 7.5 Mac test-bundle harness. Python 3.9 stdlib only; never builds or uses SSH.

prepare: generate config + inline bridge payload BEFORE the parent compiles the test app.
run: bind IPv4 loopback, seed owned generated fixtures, supervise actual native migration.
See README.md for the parent interface and evidence limits.
"""
import argparse
import datetime
import hashlib
import hmac
import json
import os
from pathlib import Path
import plistlib
import re
import secrets
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
import traceback
import uuid
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

IDENTIFIER = "io.github.tursom.RapidRAW.storage-test75"
ROOT = Path("/Users/tursom/rapidraw-storage-75.hD0dVQ")
MARKER = ".task75-synthetic-owner.json"
ASSET = "task75-sentinels/asset [copy].png"
CALLS = {
    "plugin:app|identifier": set(), "frontend_ready": set(), "storage_location_info": set(),
    "storage_location_prepare": {"folder", "restoreDefault"}, "storage_location_start": {"id"},
    "storage_location_cleanup": {"delete"}, "storage_location_cancel": set(),
    "open_viewer_window": {"title"}, "close_viewer_window": set(), "get_viewer_info": set(),
    "plugin:process|exit": {"code"},
}
DOM = {"snapshot": set(), "continueSession": set(), "doubleClickThumbnail": set(), "assetProbe": {"path"}}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def no_links(path):
    path = Path(path)
    require(path.is_absolute() and ".." not in path.parts, "Absolute literal path required: " + str(path))
    for item in [path, *path.parents]:
        require(not item.is_symlink(), "Symlink refused: " + str(item))


def inside(path, root):
    return path != root and root in path.parents


def sha(path):
    no_links(path)
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def embeds_test_identifier(path):
    # Plist edits alone must never make a production-identifier binary launchable here.
    needle = IDENTIFIER.encode("utf-8")
    tail = b""
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            data = tail + block
            if needle in data:
                return True
            tail = data[-len(needle):]
    return False


def save(path, value):
    no_links(path)
    temporary = path.with_name(path.name + ".tmp")
    no_links(temporary)
    with temporary.open("w", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write("\n")
    os.chmod(temporary, 0o600)
    temporary.replace(path)


def read_json(path):
    no_links(path)
    require(path.is_file() and path.stat().st_size < 1024 * 1024, "Missing/oversized JSON: " + str(path))
    return json.loads(path.read_text(encoding="utf-8-sig"))


def inventory(root):
    no_links(root)
    result = {}
    if not root.exists():
        return result
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in dirs + files:
            path = Path(directory) / name
            no_links(path)
            require(path.is_dir() or stat.S_ISREG(path.stat().st_mode), "Special file refused: " + str(path))
            if path.is_file():
                result[path.relative_to(root).as_posix()] = {"bytes": path.stat().st_size, "sha256": sha(path)}
    return result


def png(index=0):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xffffffff)
    rows = b"".join(b"\0" + bytes(component for x in range(640) for component in
                                     ((x + index * 31) % 256, (y + index * 53) % 256, (x + y) % 256))
                    for y in range(480))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 640, 480, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def prepare(args):
    root, app, output = Path(args.root), Path(args.app), Path(args.output_dir).absolute()
    for path in (root, app, output):
        no_links(path)
    require(root == ROOT, "Use the dedicated task75 Mac root")
    require(inside(app, root) and app.suffix == ".app", "Test .app must be below the dedicated root")
    require(1024 <= args.port <= 65535, "Use an unprivileged port")
    paths = [output / name for name in ("config.json", "bridge-config.js", "bridge-inline.html")]
    require(all(not p.exists() for p in paths), "Configuration already exists; preserve its token/build pairing")
    token = secrets.token_hex(32)
    config = {"version": 1, "identifier": IDENTIFIER, "root": str(root), "app": str(app),
              "fixture": str(root / "task75-mac-fixture"), "port": args.port, "token": token,
              "endpoint": "http://127.0.0.1:%d/%s" % (args.port, token),
              "seedSettings": str(root / "ascii-probe-02/data/settings.json")}
    output.mkdir(parents=True, exist_ok=True)
    save(paths[0], config)
    statement = "window.__TASK75_CONFIG__ = " + json.dumps({"endpoint": config["endpoint"]}) + ";\n"
    paths[1].write_text(statement, encoding="utf-8")
    bridge = Path(__file__).with_name("bridge.js").read_text(encoding="utf-8")
    # Inline, classic, deferred until all HTML is parsed. No fetch of a file:// JS asset.
    paths[2].write_text("<!-- task75 explicit TEST instrumentation -->\n<script>\n" + statement +
                        "window.addEventListener('DOMContentLoaded', () => {\n" + bridge +
                        "\n}, {once:true});\n</script>\n", encoding="utf-8")
    for path in paths:
        os.chmod(path, 0o600)
    print("Prepared config.json, bridge-config.js, bridge-inline.html in " + str(output))
    print("Parent: inject bridge-inline.html into TEST dist/index.html before compiling; then run with executable SHA256.")
    return 0


class Control:
    def __init__(self, config, output):
        self.config, self.output = config, output
        self.lock = threading.RLock()
        self.boots, self.commands = {}, {}
        self.sequence = 0
        self.server = None

    def log(self, event, **values):
        # Never log the URL token or request headers.
        with self.lock:
            with (self.output / "control.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"at": now(), "event": event, **values}, ensure_ascii=False) + "\n")

    def start(self):
        control = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def reply(self, status, value):
                body = json.dumps(value, ensure_ascii=False).encode("utf-8")
                self.send_response(status)
                origin = self.headers.get("Origin")
                if origin in ("tauri://localhost", "http://tauri.localhost", "https://tauri.localhost", "null"):
                    self.send_header("Access-Control-Allow-Origin", origin)
                    self.send_header("Vary", "Origin")
                self.send_header("Access-Control-Allow-Methods", "POST, OPTIONS")
                self.send_header("Access-Control-Allow-Headers", "Content-Type")
                self.send_header("Access-Control-Allow-Private-Network", "true")
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)

            def route(self):
                require(self.client_address[0] == "127.0.0.1", "Loopback clients only")
                require(self.headers.get("Host") == "127.0.0.1:%d" % control.config["port"], "Wrong Host")
                origin = self.headers.get("Origin")
                require(origin is None or origin in ("tauri://localhost", "http://tauri.localhost",
                                                     "https://tauri.localhost", "null"), "Wrong Origin")
                pieces = self.path.split("/")
                require(len(pieces) == 3 and hmac.compare_digest(pieces[1], control.config["token"]), "Wrong token")
                require(pieces[2] in ("hello", "next", "result"), "Unknown route")
                return pieces[2]

            def do_OPTIONS(self):
                try:
                    self.route()
                    self.reply(200, {})
                except Exception:
                    self.reply(403, {"error": "Control request refused"})

            def do_POST(self):
                self.connection.settimeout(10)
                try:
                    route = self.route()
                    require(not self.headers.get("Transfer-Encoding"), "Chunked body refused")
                    size = int(self.headers.get("Content-Length", "0"))
                    require(0 < size <= 1024 * 1024, "Invalid body size")
                    require(self.headers.get("Content-Type", "").startswith("application/json"), "JSON required")
                    data = json.loads(self.rfile.read(size))
                    boot = data.get("boot")
                    require(isinstance(boot, str) and re.fullmatch(r"[a-fA-F0-9-]{24,64}", boot), "Invalid boot UUID")
                    with control.lock:
                        if route == "hello":
                            require(data.get("label") == "main", "Only main window may attach")
                            if boot not in control.boots:
                                require(len(control.boots) < 16, "Too many boots")
                                control.boots[boot] = {"hello": data, "at": now()}
                                control.log("hello", boot=boot, hello=data)
                            value = {"ok": True}
                        else:
                            require(boot in control.boots, "Unknown boot")
                            if route == "next":
                                candidates = [item for item in control.commands.values()
                                              if item["boot"] == boot and not item["sent"]]
                                value = {"command": None}
                                if candidates:
                                    item = candidates[0]
                                    item["sent"] = True  # One delivery; never replay a mutation.
                                    value["command"] = item["command"]
                                    control.log("dispatch", boot=boot, command=item["command"])
                            else:
                                item = control.commands.get(data.get("id"))
                                require(item and item["boot"] == boot and item["sent"], "Unknown command")
                                state = data.get("state")
                                require(state in ("accepted", "resolved", "rejected"), "Unknown result state")
                                require(not item.get("terminal"), "Duplicate terminal result")
                                if state != "accepted":
                                    require(item.get("accepted"), "Result without acceptance")
                                    item["terminal"] = data
                                else:
                                    require(not item.get("accepted"), "Duplicate acceptance")
                                    item["accepted"] = data
                                control.log("result", result=data)
                                value = {"ok": True}
                    self.reply(200, value)
                except (BrokenPipeError, ConnectionResetError):
                    pass
                except Exception as error:
                    control.log("request-refused", error=type(error).__name__)
                    try:
                        self.reply(403, {"error": "Control request refused"})
                    except OSError:
                        pass

        class Server(ThreadingHTTPServer):
            address_family = socket.AF_INET
            daemon_threads = True
            allow_reuse_address = False

        self.server = Server(("127.0.0.1", self.config["port"]), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.log("listening", address="127.0.0.1", port=self.config["port"])

    def call(self, boot, name, args=None, kind="invoke", detached=False, timeout=45):
        args = args or {}
        allowed = CALLS if kind == "invoke" else DOM if kind == "dom" else {}
        require(name in allowed and set(args) == allowed[name], "Command/arguments not whitelisted")
        require(not detached or name in ("storage_location_start", "plugin:process|exit"), "Detached command refused")
        with self.lock:
            self.sequence += 1
            identifier = str(self.sequence)
            command = {"id": identifier, "kind": kind, "name": name, "args": args, "detached": detached}
            item = {"boot": boot, "command": command, "sent": False}
            self.commands[identifier] = item
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                terminal = item.get("terminal")
                if terminal:
                    require(terminal["state"] == "resolved", str(terminal))
                    return terminal.get("value")
                if detached and item.get("accepted"):
                    return {"accepted": True, "commandId": identifier, "boot": boot}
            time.sleep(.1)
        raise RuntimeError("Control timeout (not retried): " + name)

    def close(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()


class Driver:
    def __init__(self, args):
        self.args = args
        self.config = read_json(Path(args.config).absolute())
        self.root = Path(self.config["root"])
        self.fixture = Path(self.config["fixture"])
        self.app = Path(self.config["app"])
        self.output = self.fixture / "evidence"
        home = Path.home()
        self.defaults = [home / "Library/Application Support" / IDENTIFIER,
                         home / "Library/Caches" / IDENTIFIER, home / "Library/Logs" / IDENTIFIER]
        self.default = self.defaults[0]
        self.library = self.fixture / "library [generated]"
        self.custom_parent = self.fixture / "中文 [storage data]"
        self.custom = self.custom_parent / "RapidRAW Data"
        self.owner = {"kind": "task75-generated-only", "identifier": IDENTIFIER,
                      "root": str(self.root), "runId": str(uuid.uuid4()), "createdAt": now()}
        self.result = {"status": "running", "owner": self.owner, "steps": [], "attachments": [],
                       "instrumentation": "test-only injected JS + loopback HTTP; unchanged production Rust commands",
                       "notNativeUIPickerProof": True, "syntheticDOMInputTrusted": False,
                       "optional": {"cancellation": "not exercised", "existingMarkedTarget": "not exercised",
                                    "headlessMissingRoot": "separate parent test"}}
        self.exe = None
        self.control = None
        self.pid, self.boot = None, None
        self.known, self.used_boots = set(), set()
        self.expected = {}
        self.preflight_complete = False
        self.child = None

    def record(self, stage, **values):
        self.result["steps"].append({"at": now(), "stage": stage, **values})
        save(self.output / "result.json", self.result)
        print(stage, flush=True)

    def processes(self):
        # comm is the native executable path; no shell, truncated name or title matching.
        text = subprocess.check_output(["/bin/ps", "-ww", "-axo", "pid=,comm="], text=True, timeout=10)
        active = {}
        same_identifier = []
        for line in text.splitlines():
            fields = line.strip().split(None, 1)
            if len(fields) != 2:
                continue
            pid, executable = int(fields[0]), fields[1]
            if executable == str(self.exe):
                active[pid] = executable
            if ".app/Contents/MacOS/" in executable and executable != str(self.exe):
                bundle = Path(executable.split(".app/Contents/MacOS/", 1)[0] + ".app")
                # Only read bundle metadata for RapidRAW-named processes, never their user data.
                if "rapidraw" in executable.lower():
                    try:
                        with (bundle / "Contents/Info.plist").open("rb") as stream:
                            identifier = plistlib.load(stream).get("CFBundleIdentifier")
                        if identifier == IDENTIFIER:
                            same_identifier.append(pid)
                    except (OSError, ValueError):
                        raise RuntimeError("Cannot identify another RapidRAW bundle; refusing ambiguous ownership")
        require(not same_identifier, "Another executable with the isolated identifier is running: " + str(same_identifier))
        return active

    def owned(self, root):
        no_links(root)
        require(root.stat().st_uid == os.getuid(), "Generated root belongs to another OS user: " + str(root))
        require(read_json(root / MARKER) == self.owner, "Foreign/missing ownership: " + str(root))

    def verify_files(self, root, category="data"):
        self.owned(root)
        if root == self.custom and hasattr(self, "native_custom_marker"):
            require(read_json(root / ".rapidraw-data") == self.native_custom_marker, "Native custom marker changed")
        for name, expected in self.expected[category].items():
            path = root / name
            require(path.is_file() and sha(path) == expected, "Owned sentinel hash mismatch: " + str(path))
        if category == "data":
            settings = read_json(root / "settings.json")
            require(settings.get("lastRootPath") == str(self.library)
                    and settings.get("rootFolders") == [str(self.library)], "Generated library settings changed")
            require(not settings.get("aiConnectorAddress") and not settings.get("enableAiTagging"), "Unexpected AI settings")
            immich = settings.get("immich") or {}
            require(not immich.get("serverUrl") and not immich.get("server_url"), "Unexpected Immich connection")
        for path, digest in self.expected.get("library", {}).items():
            require(sha(self.library / path) == digest, "Generated original PNG changed")

    def preflight(self):
        require(sys.platform == "darwin", "Run is Mac native only; prepare is portable")
        c = self.config
        require(c.get("version") == 1 and c.get("identifier") == IDENTIFIER, "Wrong harness config")
        require(self.root == ROOT and self.fixture == self.root / "task75-mac-fixture", "Wrong dedicated root/fixture")
        require(re.fullmatch(r"[a-f0-9]{64}", c["token"]), "Invalid random token")
        require(type(c["port"]) is int and 1024 <= c["port"] <= 65535, "Invalid port")
        require(c["endpoint"] == "http://127.0.0.1:%d/%s" % (c["port"], c["token"]), "Endpoint differs")
        require(inside(self.app, self.root) and self.app.suffix == ".app", "App outside task root")
        for path in [self.root, self.app, self.fixture, *self.defaults]:
            no_links(path)
        require(self.root.is_dir() and self.app.is_dir(), "Dedicated root/test app missing")
        # Refuse ALL existing fixture/default roots BEFORE creating output, markers or directories.
        for path in [self.fixture, *self.defaults]:
            require(not path.exists(), "Existing isolated directory refused; preserve/review prior evidence: " + str(path))
        plist_path = self.app / "Contents/Info.plist"
        no_links(plist_path)
        with plist_path.open("rb") as stream:
            plist = plistlib.load(stream)
        require(plist.get("CFBundleIdentifier") == IDENTIFIER, "Bundle identifier mismatch")
        executable = plist.get("CFBundleExecutable")
        require(isinstance(executable, str) and Path(executable).name == executable, "Invalid bundle executable")
        self.exe = self.app / "Contents/MacOS" / executable
        no_links(self.exe)
        require(self.exe.is_file() and os.access(self.exe, os.X_OK), "Missing executable")
        require(sha(self.exe) == self.args.expected_sha256.lower(), "Executable SHA256 differs from parent build")
        require(embeds_test_identifier(self.exe), "Executable does not embed the isolated compiled identifier")
        require(not self.processes(), "The exact test executable is already running")
        source = Path(c["seedSettings"])
        require(source == self.root / "ascii-probe-02/data/settings.json", "Only generated ASCII probe settings permitted")
        probe = read_json(source)
        # Read only this explicit synthetic probe, never production settings, photos or keyring.
        safe = {"theme", "editorPreviewResolution", "smallThumbnailResolution", "mediumThumbnailResolution",
                "thumbnailSize", "thumbnailAspectRatio"}
        self.settings = {key: value for key, value in probe.items() if key in safe
                         and isinstance(value, (str, int, float, bool)) and len(str(value)) <= 100}
        self.settings.update({"language": "en", "lastRootPath": str(self.library), "rootFolders": [str(self.library)],
                              "pinnedFolders": [], "lastFolderState": None, "enableAiTagging": False,
                              "aiConnectorAddress": None, "immich": {"serverUrl": ""}})
        # Reject inherited injection/path overrides rather than allow a hidden second instrumentation route.
        for name in os.environ:
            require(not name.startswith(("DYLD_", "TAURI_")), "Inherited runtime override refused: " + name)
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as check:
            check.bind(("127.0.0.1", c["port"]))
        self.fixture.mkdir(mode=0o700)
        save(self.fixture / MARKER, self.owner)
        self.output.mkdir(mode=0o700)
        self.preflight_complete = True
        self.result.update({"binary": str(self.exe), "binarySha256": sha(self.exe),
                            "bundleIdentifier": plist["CFBundleIdentifier"], "defaultRoots": list(map(str, self.defaults)),
                            "probeSettings": {"path": str(source), "sha256": sha(source)},
                            "ats": plist.get("NSAppTransportSecurity", {}), "port": c["port"]})
        save(self.output / "owner.json", self.owner)
        self.control = Control(c, self.output)
        self.control.start()
        self.record("preflight")

    def seed(self):
        self.owned(self.fixture)
        for root, category in zip(self.defaults, ("data", "cache", "logs")):
            require(not root.exists(), "Isolated root appeared during preflight: " + str(root))
            root.mkdir(parents=True, mode=0o700)
            save(root / MARKER, self.owner)
            sentinel = root / ("task75-" + category + "-sentinel.json")
            save(sentinel, {"owner": self.owner, "category": category, "generatedOnly": True})
            self.expected[category] = {MARKER: sha(root / MARKER), sentinel.name: sha(sentinel)}
        files = {"task75-sentinels/settings-sentinel.json": json.dumps(self.owner).encode(),
                 "presets/task75-owned.synthetic-fixture": b"fake preset; not a loadable preset\n",
                 "luts/task75-owned.synthetic-fixture": b"fake LUT; not a loadable LUT\n",
                 "models/task75-owned.synthetic-fixture": b"fake model; never load into AI\n", ASSET: png()}
        for name, content in files.items():
            path = self.default / name
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(content)
            self.expected["data"][name] = sha(path)
        self.library.mkdir()
        save(self.library / MARKER, self.owner)
        self.expected["library"] = {MARKER: sha(self.library / MARKER)}
        for index in range(3):
            path = self.library / ("generated-%02d.png" % index)
            path.write_bytes(png(index))
            self.expected["library"][path.name] = sha(path)
        self.custom_parent.mkdir()
        save(self.custom_parent / MARKER, self.owner)
        save(self.default / "settings.json", self.settings)
        save(self.output / "sentinel-manifest.json", self.expected)
        save(self.output / "seed-settings.json", self.settings)
        for root, category in zip(self.defaults, ("data", "cache", "logs")):
            self.verify_files(root, category)
        self.record("seed-owned-generated-fixture", dataManifest=inventory(self.default))

    def call(self, name, args=None, **options):
        require(self.pid in self.processes() and self.pid in self.known, "Exact owned executable/PID is no longer active")
        return self.control.call(self.boot, name, args, **options)

    def attach(self, old_pid=None, old_boot=None):
        deadline = time.monotonic() + 120
        last = "no boot/process"
        while time.monotonic() < deadline:
            active = self.processes()
            with self.control.lock:
                boots = [boot for boot in self.control.boots if boot not in self.used_boots]
            if old_pid not in active and len(active) == 1 and len(boots) == 1:
                pid, boot = next(iter(active)), boots[0]
                require(pid != old_pid and boot != old_boot, "Restart did not replace process and WebView")
                require(pid not in self.known or old_pid is None, "PID reused from earlier stage")
                if old_pid is None:
                    require(pid == self.child.pid, "Initial PID differs from launched exact executable")
                self.pid, self.boot = pid, boot
                self.known.add(pid)
                identity = self.call("plugin:app|identifier")
                require(identity == IDENTIFIER, "Actual native identifier mismatch")
                ready = self.call("frontend_ready")
                info = self.call("storage_location_info")
                require(info.get("firstRunParent") is None and not info.get("busy"), "Unexpected first run/busy state")
                self.used_boots.add(boot)
                self.result["attachments"].append({"pid": pid, "previousPid": old_pid, "boot": boot,
                                                    "previousBoot": old_boot, "psExactExecutable": str(self.exe),
                                                    "nativeIdentifier": identity, "frontendReady": ready, "info": info})
                self.record("attached-native-process", pid=pid, boot=boot)
                return info
            if old_boot:
                with self.control.lock:
                    rejected = [item["terminal"] for item in self.control.commands.values()
                                if item["boot"] == old_boot and item["command"]["name"] == "storage_location_start"
                                and item.get("terminal", {}).get("state") == "rejected"]
                require(not rejected, "Native migration rejected: " + str(rejected))
            last = "pids=%s newBoots=%s" % (list(active), boots)
            time.sleep(.25)
        raise RuntimeError("Native restart/readiness timeout: " + last)

    def launch(self):
        require(sha(self.exe) == self.args.expected_sha256.lower(), "Executable changed before launch")
        require(not self.processes(), "Test executable appeared before launch")
        with (self.output / "app-stdout.log").open("xb") as log:
            self.child = subprocess.Popen([str(self.exe)], cwd=str(self.app.parent), stdin=subprocess.DEVNULL,
                                          stdout=log, stderr=subprocess.STDOUT, env=os.environ.copy())
        self.pid = self.child.pid
        self.known.add(self.pid)
        info = self.attach()
        require(not info["custom"] and Path(info["currentPath"]) == self.default, "Wrong initial default root")

    def wait_snapshot(self, predicate, timeout=45):
        deadline = time.monotonic() + timeout
        snapshot = None
        while time.monotonic() < deadline:
            snapshot = self.call("snapshot", kind="dom")
            if predicate(snapshot):
                return snapshot
            time.sleep(.5)
        self.record("dom-condition-timeout", snapshot=snapshot)
        raise RuntimeError("Actual DOM/image condition did not become ready")

    def preview(self, stage, active):
        self.verify_files(active)
        snap = self.wait_snapshot(lambda s: s["visibleThumbnails"] > 0 or
                                  any(b["text"].strip() == "Continue Session" and not b["disabled"] for b in s["buttons"]))
        if not snap["visibleThumbnails"]:
            self.call("continueSession", kind="dom")
        snap = self.wait_snapshot(lambda s: s["visibleThumbnails"] >= 3 and any(
            i["inThumbnail"] and i["visible"] and i["complete"] and i["naturalWidth"] > 0 for i in s["images"]))
        # Migration deliberately excludes caches. Copy the verified migrated sentinel into
        # the CURRENT thumbnails cache, the only directory authorized by the real scope.
        cache = (self.defaults[1] if active == self.default else active / "caches") / "thumbnails"
        no_links(cache)
        require(cache.is_dir(), "Actual thumbnail cache was not initialized")
        probe = cache / "task75 [copied asset].png"
        require(not probe.exists(), "Instrumented cache probe already exists")
        probe.write_bytes((active / ASSET).read_bytes())
        require(sha(probe) == self.expected["data"][ASSET], "Probe differs from migrated sentinel")
        asset = self.call("assetProbe", {"path": str(probe)}, kind="dom")
        asset["copiedFromMigratedSentinel"] = str(active / ASSET)
        require(asset["naturalWidth"] == 640 and asset["naturalHeight"] == 480, "Copied literal-path PNG did not decode")
        self.record(stage + "-library-preview", snapshot=snap, assetProtocol=asset)
        # Actual editor/Filmstrip and native viewer are optional corroboration. No React internals,
        # fabricated preview URLs, OS screenshots, permissions, or arbitrary JS evaluation.
        try:
            self.call("doubleClickThumbnail", kind="dom")
            editor = self.wait_snapshot(lambda s: s["visibleThumbnails"] == 0 and "Zoom" in s["bodyText"]
                and "generated-" in s["bodyText"] and any(
                i["visible"] and i["naturalWidth"] > 0 for i in s["images"]), timeout=25)
            self.call("open_viewer_window", {"title": "Task75 generated-only viewer"})
            viewer = self.call("get_viewer_info")
            self.call("close_viewer_window")
            self.record(stage + "-optional-editor-filmstrip-viewer", snapshot=editor, viewer=viewer,
                        syntheticInput=True, trustedInput=False)
            # Let preview/window/metadata writes settle before the native freeze check.
            time.sleep(2)
        except Exception as error:
            self.result["optional"][stage + "-editor-filmstrip-viewer"] = str(error)
            # Closing a nonexistent viewer is harmless; still only the owned application.
            try:
                self.call("close_viewer_window")
            except Exception:
                pass
            self.record(stage + "-optional-preview-unconfirmed")

    def migrate(self, stage, restore=False):
        before = self.call("storage_location_info")
        source = Path(before["currentPath"])
        self.verify_files(source)
        # The real Clerk plugin persists its startup cache outside our writer gate.
        # Exercise migration after startup/preview saves settle, like the settings flow;
        # source changes during copying must still cause the production rollback.
        deadline, stable_since, previous = time.monotonic() + 45, None, None
        while time.monotonic() < deadline:
            signature = []
            for directory, dirs, files in os.walk(source, followlinks=False):
                relative = Path(directory).relative_to(source)
                if relative == Path("."):
                    dirs[:] = [d for d in dirs if d not in {"caches", "logs", "EBWebView"}]
                signature.extend((str(relative / d), "directory") for d in dirs)
                for name in files:
                    if relative == Path(".") and name == "data-location.json":
                        continue
                    path = Path(directory) / name
                    no_links(path)
                    info = path.stat()
                    signature.append((str(relative / name), info.st_size, info.st_mtime_ns))
            signature.sort()
            if signature != previous:
                previous, stable_since = signature, time.monotonic()
            elif time.monotonic() - stable_since >= 5:
                break
            time.sleep(.25)
        else:
            raise RuntimeError("Generated source did not settle before migration")
        self.record(stage + "-source-quiescent", seconds=5)
        self.owned(self.custom_parent)
        target = self.default if restore else self.custom
        if restore:
            require(set(p.name for p in self.default.iterdir()) == {"data-location.json"}, "Default is not pointer-only before restore")
        else:
            require(not target.exists(), "Custom copy target already exists")
        plan = self.call("storage_location_prepare", {"folder": None if restore else str(self.custom_parent),
                                                        "restoreDefault": restore})
        require(Path(plan["from"]) == source and Path(plan["to"]) == target, "Unexpected native plan paths")
        require(not plan["existing"] and not plan["firstRun"] and plan["bytes"] > 0, "Expected an actual nonempty COPY plan")
        self.record(stage + "-prepared", plan=plan, sourceManifest=inventory(source))
        old_pid, old_boot = self.pid, self.boot
        accepted = self.call("storage_location_start", {"id": plan["id"]}, detached=True)
        self.record(stage + "-accepted-before-invoke", accepted=accepted)
        info = self.attach(old_pid, old_boot)
        require(Path(info["currentPath"]) == target and info["custom"] == (not restore), "Wrong root after native restart")
        pending = info.get("pendingCleanup")
        require(pending and pending["ask"] and not pending.get("automatic"), "Explicit cleanup consent missing")
        self.verify_files(target)
        if not restore:
            marker = read_json(target / ".rapidraw-data")
            require(marker.get("version") == 1 and marker.get("application") == "RapidRAW", "Invalid native custom marker")
            uuid.UUID(marker["id"])
            self.native_custom_marker = marker
        self.record(stage + "-restarted-and-hash-verified", info=info, targetManifest=inventory(target))
        return info

    def cleanup(self, stage, delete, allowed):
        info = self.call("storage_location_info")
        pending = info.get("pendingCleanup")
        require(pending, "Missing native pending cleanup")
        paths = [Path(value) for value in pending["paths"]]
        require(len(paths) == len(allowed) and set(paths) == set(allowed), "Native consent paths differ from exact owned roots")
        active = Path(info["currentPath"])
        self.verify_files(active)
        snapshots = {}
        for root in paths:
            category = "cache" if root == self.defaults[1] else "logs" if root == self.defaults[2] else "data"
            self.verify_files(root, category)
            if root == self.custom:
                require(read_json(root / ".rapidraw-data") == self.native_custom_marker, "Native custom marker changed")
                require(pending.get("customMarkers", {}).get(str(root)) == self.native_custom_marker["id"], "Native deletion identity differs")
            snapshots[str(root)] = inventory(root)
        self.record(stage + "-consent", delete=delete, exactPaths=list(map(str, paths)), oldManifests=snapshots)
        value = self.call("storage_location_cleanup", {"delete": delete})
        if delete:
            require(value.get("pendingCleanup") is None, "Delete did not clear pending cleanup")
            for root in paths:
                if root == self.default:
                    require(root.is_dir() and set(p.name for p in root.iterdir()) == {"data-location.json"},
                            "Old default must preserve ONLY the fixed pointer")
                    pointer = read_json(root / "data-location.json")
                    require(pointer["mode"] == "custom" and Path(pointer["root"]) == self.custom, "Preserved pointer differs")
                else:
                    require(not root.exists(), "Owned retired root survived delete: " + str(root))
        else:
            retained = value.get("pendingCleanup")
            require(retained and not retained["ask"] and not retained.get("automatic"), "Keep did not dismiss consent")
            require(retained["paths"] == pending["paths"], "Keep changed consent paths")
            for root in paths:
                previous, current = dict(snapshots[str(root)]), inventory(root)
                if root == self.default:
                    previous.pop("data-location.json", None)
                    current.pop("data-location.json", None)
                require(previous == current, "Keep changed retired generated bytes: " + str(root))
        self.verify_files(active)
        self.record(stage + "-verified", before=info, after=value)

    def close(self):
        if not self.exe or not self.known:
            return
        active = self.processes()
        if not active:
            if self.child:
                self.child.poll()
            return
        # Restart can fail readiness after spawning a replacement: exact path + previously
        # absent process + unique ID are required before fallback normal quit.
        require(len(active) == 1, "Ambiguous test processes; no close attempted")
        pid = next(iter(active))
        require(sha(self.exe) == self.args.expected_sha256.lower(), "Executable changed; no close attempted")
        method = "plugin:process|exit"
        if pid == self.pid and self.boot:
            try:
                self.call("plugin:process|exit", {"code": 0}, detached=True, timeout=5)
            except Exception:
                method = "osascript normal quit by unique bundle identifier"
        else:
            method = "osascript normal quit by unique bundle identifier"
        if method.startswith("osascript"):
            # Never launch an absent bundle and never send quit to a production identifier.
            require(list(self.processes()) == [pid], "Ownership changed before normal quit")
            subprocess.run(["/usr/bin/osascript", "-e", 'tell application id "' + IDENTIFIER + '" to quit'],
                           check=True, timeout=15, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if not self.processes():
                if self.child:
                    self.child.poll()
                self.record("normal-exit", pid=pid, method=method)
                return
            time.sleep(.25)
        # A delivered process-exit ACK may precede a lost HTTP reply: fallback only after
        # rechecking the exact bundle process. No signals, killall, or forced termination.
        if method == "plugin:process|exit" and list(self.processes()) == [pid]:
            subprocess.run(["/usr/bin/osascript", "-e", 'tell application id "' + IDENTIFIER + '" to quit'],
                           check=True, timeout=15, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if not self.processes():
                    self.record("normal-exit", pid=pid, method="osascript fallback after exit ACK")
                    return
                time.sleep(.25)
        raise RuntimeError("Owned test app did not exit normally; evidence retained; no force kill attempted")

    def run(self):
        try:
            self.preflight()
            self.seed()
            self.launch()
            self.preview("initial-default", self.default)
            self.migrate("default-to-custom-copy")
            self.preview("copied-custom-literal-path", self.custom)
            self.cleanup("keep-old-defaults", False, self.defaults)
            self.cleanup("delete-old-defaults", True, self.defaults)
            self.migrate("custom-to-default-copy", restore=True)
            self.preview("restored-default", self.default)
            self.cleanup("keep-old-custom", False, [self.custom])
            self.cleanup("delete-old-custom", True, [self.custom])
            self.close()
            self.verify_files(self.default)
            save(self.output / "final-default-manifest.json", inventory(self.default))
            self.result["status"] = "passed"
        except (Exception, KeyboardInterrupt):
            self.result["status"] = "failed"
            self.result["error"] = traceback.format_exc()
        finally:
            if self.preflight_complete:
                try:
                    self.close()
                except Exception:
                    self.result["status"] = "failed"
                    self.result["normalExitError"] = traceback.format_exc()
                # Logs are only from this owned fixture; do not scan OS/user log directories.
                log = self.output / "app-stdout.log"
                if log.is_file():
                    with log.open("rb") as stream:
                        stream.seek(max(0, log.stat().st_size - 2 * 1024 * 1024))
                        lines = stream.read().decode("utf-8", "replace").splitlines()
                    gpu = [line[:2000] for line in lines if re.search(r"WGPU display surface|wgpu|Metal|GPU adapter", line, re.I)][-100:]
                    save(self.output / "native-gpu-log-extract.json", {"lines": gpu,
                         "limit": "optional native log corroboration; not pixel/screenshot proof"})
                self.result["finishedAt"] = now()
                save(self.output / "result.json", self.result)
            if self.control:
                self.control.close()
            print(json.dumps(self.result, ensure_ascii=False, indent=2))
        return 0 if self.result["status"] == "passed" else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    config = commands.add_parser("prepare", help="Generate config/inline bridge only; no build or launch")
    config.add_argument("--root", default=str(ROOT))
    config.add_argument("--app", required=True, help="Future test-only bundle path inside the dedicated Mac root")
    config.add_argument("--port", type=int, default=9875)
    config.add_argument("--output-dir", default=str(Path(__file__).absolute().parent / "prepared"))
    run = commands.add_parser("run", help="Mac native supervisor; existing compiled test bundle required")
    run.add_argument("--config", required=True)
    run.add_argument("--expected-sha256", required=True, help="SHA256 of .app/Contents/MacOS/<CFBundleExecutable>")
    args = parser.parse_args()
    if args.command == "prepare":
        return prepare(args)
    require(re.fullmatch(r"[a-fA-F0-9]{64}", args.expected_sha256), "Expected SHA256 must be 64 hex characters")
    return Driver(args).run()


if __name__ == "__main__":
    sys.exit(main())
