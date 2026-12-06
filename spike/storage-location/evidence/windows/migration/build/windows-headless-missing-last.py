import hashlib,json,os,subprocess
from pathlib import Path
root=Path(r'E:/projects/tbt/rapidraw-task75-cb6d75eb6f')
fixture=root/'task75-synthetic-fixture-final2'
data=Path(os.environ['APPDATA'])/'io.github.tursom.RapidRAW.storage-test75'
owner=json.loads((fixture/'.task75-synthetic-owner.json').read_text(encoding='utf-8'))
assert json.loads((data/'.task75-synthetic-owner.json').read_text(encoding='utf-8'))==owner
pointer=data/'data-location.json'
original=pointer.read_bytes()
assert json.loads(original)['mode']=='default'
missing=fixture/'disconnected-custom'/'RapidRAW Data'
assert not missing.exists()
output=fixture/'must-not-be-exported.jpg'
assert not output.exists()
def snapshot():
    return {str(p.relative_to(data)):hashlib.sha256(p.read_bytes()).hexdigest() for p in data.rglob('*') if p.is_file() and p!=pointer}
before=snapshot()
bad={'version':1,'mode':'custom','root':str(missing)}
exe=fixture/'runtime/RapidRAW.exe'
result={}
try:
    temporary=pointer.with_name('.headless-missing-test.tmp')
    with temporary.open('x',encoding='utf-8') as stream:json.dump(bad,stream)
    temporary.replace(pointer)
    run=subprocess.run([str(exe),'export',str(root/'运行 [storage-scope-fix-05]/fixtures/generated-01.png'),'--output',str(output)],stdin=subprocess.DEVNULL,capture_output=True,text=True,encoding='utf-8',errors='replace',timeout=20)
    result={'exitCode':run.returncode,'stderr':run.stderr,'stdout':run.stdout,'missingRootCreated':missing.exists(),'outputCreated':output.exists(),'defaultDataUnchanged':snapshot()==before}
finally:
    temporary=pointer.with_name('.headless-missing-restore.tmp')
    with temporary.open('xb') as stream:stream.write(original)
    temporary.replace(pointer)
    result['pointerRestored']=pointer.read_bytes()==original
result['passed']=result.get('exitCode')==2 and not result.get('missingRootCreated',True) and not result.get('outputCreated',True) and result.get('defaultDataUnchanged',False) and result['pointerRestored']
(fixture/'evidence/headless-missing.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8')
print(json.dumps(result,ensure_ascii=False,indent=2))
raise SystemExit(0 if result['passed'] else 1)
