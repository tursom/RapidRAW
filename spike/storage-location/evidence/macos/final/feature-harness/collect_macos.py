#!/usr/bin/env python3
"""Archive allowlisted task75 evidence only; no app profiles, secrets, or generated photos."""
import hashlib
import json
from pathlib import Path
import tarfile
from macos_harness import ROOT, no_links, read_json, require, save, sha


def main():
    source = ROOT / "feature-source"
    inputs = read_json(Path(__file__).with_name("source-inputs.json"))
    checked, adjusted = {}, []
    for name, expected in inputs.items():
        path = source / name
        if name == "dist/index.html":
            path = ROOT / "build/feature-original-index.html"
            adjusted.append({"path": name, "verification": "original pre-instrumentation index backup"})
        elif name == "spike/storage-location/core-tests/Cargo.lock":
            adjusted.append({"path": name, "verification": "isolated Mac test lockfile resolved offline; app lock unchanged"})
            continue
        require(sha(path) == expected, "Input mismatch: " + name)
        checked[name] = expected
    report = {"sourceCommit": "e162d6bb", "filesVerified": len(checked), "inputs": checked,
              "explicitTestAdjustments": adjusted, "productionRustChanged": False}
    save(ROOT / "build/feature-native-source-verification.json", report)
    names = ["build/feature-build.log", "build/feature-build-result.json",
             "build/feature-build-driver.py", "build/feature-instrumented-build.log",
             "build/feature-instrumented-build-result.json", "build/feature-instrumented-build-driver.py",
             "build/feature-core-tests.log", "build/feature-core-clippy.log", "build/feature-core-result.json",
             "build/feature-core-driver.py", "build/feature-headless-missing.json",
             "build/feature-instrumentation.json", "build/feature-normal-roots-before.json",
             "build/feature-rollback-observation.json", "build/feature-native-source-verification.json",
             "build/pure-feature/build.json", "feature-harness/macos_harness.py", "feature-harness/bridge.js",
             "feature-harness/additional_harness.py", "feature-harness/finalize_macos.py",
             "feature-harness/collect_macos.py", "feature-source/spike/storage-location/core-tests/Cargo.lock"]
    # Only diagnostic evidence directories. Dataset/profile roots and inline bridge config are excluded.
    for sub in ("evidence", "additional-evidence"):
        folder = ROOT / "task75-mac-fixture" / sub
        result = "result.json" if sub == "evidence" else "additional-result.json"
        require(read_json(folder / result)["status"] == "passed", "Unsuccessful result refused")
        for path in folder.iterdir():
            require(path.is_file() and path.suffix in {".json", ".jsonl", ".log"}, "Unexpected evidence file")
            names.append(str(path.relative_to(ROOT)))
    files = []
    missing = []
    for name in names:
        path = ROOT / name
        no_links(path)
        if path.is_file():
            files.append((name, path))
        else:
            missing.append(name)
    destination = ROOT / "build/final-feature-evidence.tar.gz"
    require(not destination.exists(), "Evidence archive already exists")
    with tarfile.open(destination, "w:gz") as archive:
        for name, path in files:
            archive.add(path, arcname=name, recursive=False)
    metadata = {"path": str(destination), "sha256": sha(destination), "bytes": destination.stat().st_size,
                "files": [{"path": name, "sha256": sha(path), "bytes": path.stat().st_size} for name, path in files],
                "optionalMissing": missing}
    save(ROOT / "build/final-feature-evidence-archive.json", metadata)
    print(json.dumps(metadata, indent=2))


if __name__ == "__main__":
    main()
