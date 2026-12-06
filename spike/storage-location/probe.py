#!/usr/bin/env python3
"""Run the full debug application in a fresh, disposable data directory.

No user files are copied or deleted. Close RapidRAW normally to finish collection.
Snapshots record metadata only; paths can be private. Review before sharing.
The debug probe uses an independent macOS WebKit store and disables system
keyring access; all app-owned data uses a fresh directory.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import struct
import sys
import time
import uuid
import zlib

IDENTIFIER = "io.github.tursom.RapidRAW"
ASSET_PREFIX = "RAPIDRAW_STORAGE_PROBE_ASSET "
INSTRUMENTATION_MARKER = b"independent macOS WKWebView store"


def fingerprint(executable):
    """Reject normal/release executables before they can open the user's data."""
    digest = hashlib.sha256()
    instrumented = False
    tail = b""
    with executable.open("rb") as stream:
        while block := stream.read(1024 * 1024):
            digest.update(block)
            instrumented |= INSTRUMENTATION_MARKER in tail + block
            tail = block[-len(INSTRUMENTATION_MARKER):]
    return digest.hexdigest(), instrumented


def write_json(path, value):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)


def create_fixture(path):
    """Generate a lossless image without opening any user photos or using Pillow."""
    width, height = 640, 480
    pixels = bytearray()
    for y in range(height):
        pixels.append(0)
        for x in range(width):
            pixels.extend((x * 255 // width, y * 255 // height, (x + y) % 256))
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    path.write_bytes(
        b'\x89PNG\r\n\x1a\n'
        + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0))
        + chunk(b'IDAT', zlib.compress(pixels)) + chunk(b'IEND', b'')
    )


def default_roots():
    if sys.platform == "win32":
        return {
            "roaming": Path(os.environ["APPDATA"]) / IDENTIFIER,
            "local": Path(os.environ["LOCALAPPDATA"]) / IDENTIFIER,
            "temp": Path(os.environ["TEMP"]),
        }
    if sys.platform == "darwin":
        library = Path.home() / "Library"
        return {
            "data": library / "Application Support" / IDENTIFIER,
            "cache": library / "Caches" / IDENTIFIER,
            "logs": library / "Logs" / IDENTIFIER,
            "webkit": library / "WebKit" / IDENTIFIER,
            "httpStorage": library / "HTTPStorages" / IDENTIFIER,
        }
    return {
        "data": Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share")) / IDENTIFIER,
        "config": Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / IDENTIFIER,
        "cache": Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / IDENTIFIER,
    }


def snapshot(roots):
    result = {}
    for name, root in roots.items():
        entries = {}
        errors = []
        root_metadata = None

        def onerror(error):
            errors.append(str(error))

        try:
            stat = root.stat()
            root_metadata = {"modifiedNs": stat.st_mtime_ns, "mode": stat.st_mode}
            for directory, directories, files in os.walk(root, followlinks=False, onerror=onerror):
                for item in directories + files:
                    path = Path(directory) / item
                    try:
                        stat = path.lstat()
                        entries[str(path.relative_to(root))] = {
                            "size": stat.st_size,
                            "modifiedNs": stat.st_mtime_ns,
                            "mode": stat.st_mode,
                        }
                    except OSError as error:
                        errors.append(str(error))
        except FileNotFoundError:
            pass
        except OSError as error:
            errors.append(str(error))
        result[name] = {"path": str(root), "rootMetadata": root_metadata, "entries": entries, "errors": errors}
    return result


def changes(before, after):
    result = {}
    for name, old in before.items():
        new = after[name]
        old_entries = old["entries"]
        new_entries = new["entries"]
        result[name] = {
            "path": old["path"],
            "rootChanged": old["rootMetadata"] != new["rootMetadata"],
            "added": sorted(new_entries.keys() - old_entries.keys()),
            "removed": sorted(old_entries.keys() - new_entries.keys()),
            "modified": sorted(
                key for key in old_entries.keys() & new_entries.keys()
                if old_entries[key] != new_entries[key]
            ),
            "snapshotComplete": not old["errors"] and not new["errors"],
        }
    return result


def asset_reports(log):
    reports = []
    for line in log.splitlines():
        if ASSET_PREFIX in line:
            try:
                reports.append(json.loads(line.split(ASSET_PREFIX, 1)[1]))
            except json.JSONDecodeError:
                reports.append({"loaded": False, "error": "malformed asset log", "line": line})
    return reports


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path, help="Full-app debug executable, not installer")
    parser.add_argument("--output", required=True, type=Path, help="New directory on the test data disk")
    parser.add_argument("--library-first", action="store_true", help="Start in the generated fixture library to verify actual thumbnail cards")
    args = parser.parse_args()
    executable = args.exe.resolve(strict=True)
    executable_hash, instrumented = fingerprint(executable)
    if not instrumented:
        parser.error("This executable does not contain the temporary debug preflight. Build this branch with --debug")
    output = args.output.absolute()
    if sys.platform == "win32" and output.drive.casefold() == os.environ.get("SystemDrive", "C:").casefold():
        parser.error("Use a test directory outside the system drive for the Windows preflight")
    roots = default_roots()
    for root in roots.values():
        if output == root.absolute() or root.absolute() in output.parents:
            parser.error("The output must be outside all default directories being observed")
    output.mkdir(parents=True, exist_ok=False)
    token = uuid.uuid4().hex
    (output / ".rapidraw-storage-probe").write_text(token, encoding="utf-8")
    fixtures = output / "fixtures"
    fixtures.mkdir()
    create_fixture(fixtures / "generated-01.png")
    create_fixture(fixtures / "generated-02.png")
    write_json(output / "run.json", {
        "schemaVersion": 1,
        "system": platform.platform(),
        "python": platform.python_version(),
        "executable": str(executable),
        "sha256": executable_hash,
        "output": str(output),
        "startedAt": time.time(),
    })
    before = snapshot(roots)
    write_json(output / "before.json", before)
    env = os.environ.copy()
    env["RAPIDRAW_STORAGE_PROBE_ROOT"] = str(output)
    env["RAPIDRAW_STORAGE_PROBE_TOKEN"] = token
    env["RAPIDRAW_STORAGE_PROBE_FIXTURES"] = str(fixtures)
    env["RUST_LOG"] = "info"
    print("Other RapidRAW instances must be closed. Close this test app normally when finished.")
    print(f"Test output: {output}", flush=True)
    # Inherit no open shell and do not open a user photo automatically.
    with (output / "stdout.log").open("xb") as stdout, (output / "stderr.log").open("xb") as stderr:
        command = [str(executable)]
        if not args.library_first:
            command.append(str(fixtures / "generated-01.png"))
        process = subprocess.Popen(command, env=env, cwd=executable.parent, stdout=stdout, stderr=stderr)
        write_json(output / "process.json", {"pid": process.pid, "executable": str(executable)})
        try:
            exit_code = process.wait()
        except KeyboardInterrupt:
            print("Collection interrupted. Close the test application normally; evidence remains in", output)
            return 130
    after = snapshot(roots)
    write_json(output / "after.json", after)
    delta = changes(before, after)
    write_json(output / "default-directory-changes.json", delta)
    native_path = output / "native.json"
    native = json.loads(native_path.read_text(encoding="utf-8")) if native_path.is_file() else None
    log_path = output / "data/logs/app.log"
    reports = asset_reports(log_path.read_text(encoding="utf-8", errors="replace")) if log_path.is_file() else []
    observed = snapshot({"testData": output / "data"})["testData"]
    write_json(output / "test-data.json", observed)
    report = {
        "schemaVersion": 1,
        "platform": sys.platform,
        "exitCode": exit_code,
        "native": native,
        "assetReports": reports,
        "directoryResolutionPassed": bool(native and native.get("directoriesMatch")),
        "syntheticAssetPassed": bool(reports) and all(item.get("loaded") for item in reports),
        "logAtOverride": log_path.is_file(),
        "webView2DirectoryObserved": (output / "data/EBWebView").is_dir() if sys.platform == "win32" else None,
        "defaultDirectoryChanges": delta,
        "snapshotComplete": all(item["snapshotComplete"] for item in delta.values()) and not observed["errors"],
        "acceptance": "Pending manual review: real thumbnail workflow, system-drive deltas, WebView data, screenshots. Linux is not target-platform acceptance.",
    }
    write_json(output / "report.json", report)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    ok = report["directoryResolutionPassed"] and report["syntheticAssetPassed"] and report["logAtOverride"]
    # A successful collection still needs human review; never return a gate-pass signal.
    return 2 if ok and exit_code == 0 and report["snapshotComplete"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
