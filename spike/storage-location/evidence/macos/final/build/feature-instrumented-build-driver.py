from pathlib import Path
import subprocess,os,json,time,shutil,hashlib
root=Path('/Users/tursom/rapidraw-storage-75.hD0dVQ')
env=os.environ.copy();env.update({'PATH': '/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin', 'CARGO_HOME': '/Users/tursom/rapidraw-macos-test.veHEH4/runs/fixed-20261115T035952Z/cargo-home', 'CARGO_TARGET_DIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/target', 'TMPDIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/tmp', 'RAPIDRAW_RUNTIME_DIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/build/runtime', 'CARGO_PROFILE_DEV_DEBUG': '0', 'CARGO_PROFILE_DEV_OPT_LEVEL': '0', 'CARGO_TERM_COLOR': 'never', 'TAURI_CONFIG': '{"identifier": "io.github.tursom.RapidRAW.storage-test75"}'})
command=["/opt/homebrew/bin/cargo","build","--locked","--offline","--features","tauri/custom-protocol","--config",'profile.dev.package."*".opt-level=0']
start=time.time()
with (root/"build/feature-instrumented-build.log").open("x") as log:
 result=subprocess.run(command,cwd=root/"feature-source/src-tauri",env=env,stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT)
record={"exitCode":result.returncode,"startedAt":start,"finishedAt":time.time(),"command":command}
if result.returncode==0:
 app=root/"RapidRAW Storage Feature Test.app"
 exe=app/"Contents/MacOS/RapidRAW"
 shutil.copy2(root/"target/debug/RapidRAW",exe)
 signed=subprocess.run(["/usr/bin/codesign","--force","--deep","--sign","-",str(app)],capture_output=True,text=True)
 record["signExitCode"]=signed.returncode
 record["signStderr"]=signed.stderr
 record["executableSha256"]=hashlib.sha256(exe.read_bytes()).hexdigest()
(root/"build/feature-instrumented-build-result.json").write_text(json.dumps(record,indent=2))
