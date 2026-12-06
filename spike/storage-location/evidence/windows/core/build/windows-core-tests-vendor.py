from pathlib import Path
import subprocess,os,json,datetime,traceback
root=Path(r'E:/projects/tbt/rapidraw-task75-cb6d75eb6f')
result={'startedAt':datetime.datetime.now(datetime.timezone.utc).isoformat()}
try:
    setup=subprocess.run(['cmd.exe','/d','/c',str(root/'build/msvc-env.cmd')],capture_output=True,text=True)
    if setup.returncode:raise RuntimeError(setup.stdout+setup.stderr)
    env=os.environ.copy()
    for line in setup.stdout.splitlines():
        if '=' in line and not line.startswith('='):
            key,value=line.split('=',1);env[key]=value
    env.update(CARGO_HOME=str(root/'cargo-home'),CARGO_TARGET_DIR=str(root/'core-tests-target'),CARGO_TERM_COLOR='never',CARGO_INCREMENTAL='0')
    command=[r'C:/Users/tursom/.cargo/bin/cargo.exe','test','--manifest-path',str(root/'source/spike/storage-location/core-tests/Cargo.toml'),'--locked','--offline']
    result['command']=command
    with (root/'build/windows-core-tests-vendor.log').open('x',encoding='utf-8') as log:
        manifest=root/'source/spike/storage-location/core-tests/Cargo.toml'
        lock=manifest.with_name('Cargo.lock')
        lock.rename(manifest.with_name('Cargo.lock-linux-input'))
        generated=subprocess.run([command[0],'generate-lockfile','--manifest-path',str(manifest),'--offline'],cwd=root/'source/src-tauri',env=env,stdout=log,stderr=subprocess.STDOUT)
        if generated.returncode:raise RuntimeError('Cannot resolve the isolated test harness against the native vendor snapshot')
        run=subprocess.run(command,cwd=root/'source/src-tauri',env=env,stdout=log,stderr=subprocess.STDOUT)
    result['exitCode']=run.returncode
except BaseException:
    result.update(exitCode=1,error=traceback.format_exc())
result['finishedAt']=datetime.datetime.now(datetime.timezone.utc).isoformat()
(root/'build/windows-core-tests-vendor-result.json').write_text(json.dumps(result,indent=2),encoding='utf-8')
