import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
import traceback

root = Path(__file__).resolve().parent.parent
label = sys.argv[1] if len(sys.argv) > 1 else "initial"
result = {"startedAt": datetime.datetime.now(datetime.timezone.utc).isoformat()}
try:
    env = os.environ.copy()
    vswhere = Path(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe")
    install = subprocess.check_output([
        str(vswhere), "-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"
    ], text=True).strip()
    vc = Path(install) / "Common7/Tools/VsDevCmd.bat"
    setup_script = root / "build/msvc-env.cmd"
    setup_script.write_text(f'@echo off\ncall "{vc}" -no_logo -arch=x64 -host_arch=x64\nif errorlevel 1 exit /b %errorlevel%\nset\n')
    setup = subprocess.run(["cmd.exe", "/d", "/c", str(setup_script)], capture_output=True, text=True)
    if setup.returncode:
        raise RuntimeError(f"MSVC environment failed: {setup.stdout}\n{setup.stderr}")
    for line in setup.stdout.splitlines():
        if "=" in line and not line.startswith("="):
            key, value = line.split("=", 1)
            env[key] = value
    env.update({
        "CARGO_HOME": str(root / "cargo-home"),
        "CARGO_TARGET_DIR": str(root / "target"),
        "RAPIDRAW_RUNTIME_DIR": r"E:\projects\tbt\rapidraw-task6-source5-bc-20261203-080746\dependencies\runtime",
        "CARGO_INCREMENTAL": "0",
        "CARGO_TERM_COLOR": "never",
        "TEMP": str(root / "tmp"),
        "TMP": str(root / "tmp"),
    })
    if label.startswith("feature"):
        env["TAURI_CONFIG"] = json.dumps({"identifier": "io.github.tursom.RapidRAW.storage-test75"})
        result["testIdentifier"] = "io.github.tursom.RapidRAW.storage-test75"
    config = root / "cargo-home/config.toml"
    cache_config = Path(r"E:\projects\tbt\rapidraw-task6-source5-bc-20261203-080746\dependencies\cargo-home\config.toml")
    config.write_text(cache_config.read_text() + '\n[profile.dev]\nopt-level = 0\ndebug = 0\n[profile.dev.package."*"]\nopt-level = 0\n', encoding="utf-8")
    command = [r"C:\Users\tursom\.cargo\bin\cargo.exe", "build", "--locked", "--offline", "--features", "tauri/custom-protocol"]
    result["command"] = command
    result["compiler"] = subprocess.check_output([r"C:\Users\tursom\.cargo\bin\rustc.exe", "--version"], cwd=root / "source/src-tauri", env=env, text=True).strip()
    (root / ("build/started.json" if label == "initial" else f"build/started-{label}.json")).write_text(json.dumps(result, indent=2), encoding="utf-8")
    vendor = None
    if not (root / "build/vendor.tar.gz").exists():
        vendor_log = (root / "build/vendor-archive.log").open("xb")
        vendor = subprocess.Popen([
            "tar.exe", "-czf", str(root / "build/vendor.tar.gz"), "-C",
            r"E:\projects\tbt\rapidraw-task6-source5-bc-20261203-080746\dependencies", "vendor",
        ], stdout=vendor_log, stderr=subprocess.STDOUT)
        (root / "build/vendor-pid.txt").write_text(str(vendor.pid))
    with (root / ("build/cargo.log" if label == "initial" else f"build/cargo-{label}.log")).open("xb") as log:
        child = subprocess.run(command, cwd=root / "source/src-tauri", env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
    result["exitCode"] = child.returncode
    if vendor:
        result["vendorArchiveExitCode"] = vendor.wait()
        vendor_log.close()
except Exception:
    result["error"] = traceback.format_exc()
    result["exitCode"] = 1
result["finishedAt"] = datetime.datetime.now(datetime.timezone.utc).isoformat()
(root / ("build/result.json" if label == "initial" else f"build/result-{label}.json")).write_text(json.dumps(result, indent=2), encoding="utf-8")
