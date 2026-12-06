#!/usr/bin/env python3
"""Preserve task75 isolated data after successful native tests; never touch normal data."""
import json
import os
from pathlib import Path
import stat
import subprocess
import time
from macos_harness import IDENTIFIER, ROOT, MARKER, no_links, read_json, require, save, sha


def main():
    fixture = ROOT / "task75-mac-fixture"
    owner = read_json(fixture / MARKER)
    require(read_json(fixture / "evidence/result.json")["status"] == "passed", "Main native test incomplete")
    extra = fixture / "additional-evidence/additional-result.json"
    require(extra.is_file() and read_json(extra)["status"] == "passed", "Additional native test incomplete")
    ps = subprocess.check_output(["/bin/ps", "-ww", "-axo", "pid=,comm="], text=True)
    matches = [line.strip() for line in ps.splitlines()
               if str(ROOT) in line and "RapidRAW" in line and ".app/Contents/MacOS/" in line]
    require(not matches, "Owned app still active: " + str(matches))
    home = Path.home()
    roots = [home / "Library/Application Support" / IDENTIFIER,
             home / "Library/Caches" / IDENTIFIER, home / "Library/Logs" / IDENTIFIER]
    before = read_json(ROOT / "build/feature-normal-roots-before.json")
    require(all(not row["exists"] and not row["errors"] for row in before["roots"]), "Expected normal roots absent before tests")
    normal = []
    for row in before["roots"]:
        path = Path(row["path"])
        exists = os.path.lexists(path)
        normal.append({"path": str(path), "exists": exists, "unchanged": not exists})
    require(all(row["unchanged"] for row in normal), "Normal namespace appeared; stop and review")
    require(read_json(roots[0] / MARKER) == owner, "Active generated data owner differs")
    pointer = read_json(roots[0] / "data-location.json")
    require(pointer["mode"] == "default" and not pointer.get("pendingCleanup"), "Pointer still custom/pending cleanup")
    expected = read_json(fixture / "evidence/sentinel-manifest.json")
    for name, digest in expected["data"].items():
        require(sha(roots[0] / name) == digest, "Data sentinel changed: " + name)
    moves = []
    for root, label in zip(roots, ("data", "cache", "logs")):
        no_links(root)
        require(root.is_dir() and root.stat().st_uid == os.getuid(), "Isolated root ownership differs")
        target = fixture / ("completed-default-" + label)
        no_links(target)
        require(not target.exists(), "Preserved destination already exists")
        # Caches/logs were recreated by this exact isolated run after native deletion.
        # Their initial markers were intentionally deleted; unique-ID provenance applies.
        root.rename(target)
        moves.append({"from": str(root), "to": str(target), "preserved": True,
                      "authority": "exact generated dataset marker" if label == "data" else
                      "isolated identifier; absent before run; recreated by native round trip"})
    removed = []
    lock = roots[0].parent / ("." + IDENTIFIER + ".data-use.lock")
    no_links(lock)
    if lock.exists():
        info = lock.lstat()
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_size == 0, "Unexpected lock")
        lock.unlink()
        removed.append({"path": str(lock), "kind": "owned zero-length admission lock"})
    # /tmp is the system symlink to /private/tmp on macOS; inspect its literal target.
    sock = Path("/private/tmp") / (IDENTIFIER + "_si.sock")
    no_links(sock)
    if os.path.lexists(sock):
        info = sock.lstat()
        require(stat.S_ISSOCK(info.st_mode) and info.st_uid == os.getuid(), "Unexpected single-instance socket")
        sock.unlink()
        removed.append({"path": str(sock), "kind": "owned single-instance socket; no app active"})
    residue = []
    for part in ("WebKit", "HTTPStorages", "Preferences", "Saved Application State"):
        suffix = ".plist" if part == "Preferences" else ".savedState" if part == "Saved Application State" else ""
        path = home / "Library" / part / (IDENTIFIER + suffix)
        no_links(path)
        residue.append({"path": str(path), "exists": path.exists(),
                        "action": "preserved; system-managed isolated test profile"})
    report = {"status": "passed", "capturedAt": time.time(), "ownedAppsRemaining": 0,
              "normalProductionRoots": normal, "moves": moves, "removed": removed,
              "systemManagedResidue": residue, "generatedData": "preserved in dedicated task75 root",
              "normalUserDataMovedOrDeleted": False,
              "claimLimit": "Snapshots are namespace observations, not process-level write attribution or zero-system-drive-write proof"}
    save(fixture / "evidence/environment-cleanup.json", report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
