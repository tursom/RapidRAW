import subprocess,json,time
from pathlib import Path
root=Path('/Users/tursom/rapidraw-storage-75.hD0dVQ')
import os
env=os.environ.copy();env.update({'PATH': '/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin', 'CARGO_HOME': '/Users/tursom/rapidraw-macos-test.veHEH4/runs/fixed-20261115T035952Z/cargo-home', 'CARGO_TARGET_DIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/target', 'TMPDIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/tmp', 'RAPIDRAW_RUNTIME_DIR': '/Users/tursom/rapidraw-storage-75.hD0dVQ/build/runtime', 'CARGO_PROFILE_DEV_DEBUG': '0', 'CARGO_PROFILE_DEV_OPT_LEVEL': '0', 'CARGO_TERM_COLOR': 'never', 'TAURI_CONFIG': '{"identifier": "io.github.tursom.RapidRAW.storage-test75"}'})
command=['/opt/homebrew/bin/cargo', 'build', '--locked', '--offline', '--features', 'tauri/custom-protocol', '--config', 'profile.dev.package."*".opt-level=0']
start=time.time()
with (root/"build/feature-build.log").open("x") as log:
 result=subprocess.run(command,cwd=root/"feature-source/src-tauri",env=env,stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT)
(root/"build/feature-build-result.json").write_text(json.dumps({"command":command,"exitCode":result.returncode,"startedAt":start,"finishedAt":time.time(),"testIdentifier":"io.github.tursom.RapidRAW.storage-test75","sourceCommit":"e162d6bb"},indent=2))
