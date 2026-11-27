"""Curator batch recorder. The source state is never booted or changed.

One disposable APFS clone, one VM, no input injection or account actions.
Games that need a launcher, sign-in or confirmation remain skipped. A batch
can be resumed; only closed captures with a stable Steam build are accepted.
"""
from pathlib import Path
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import time
import datetime

ROOT=Path(__file__).resolve().parents[1]
GUEST_HOST="127.0.0.1"  # the guest SSH port is forwarded on loopback only
RPC="""import json,socket,sys
s=socket.socket(socket.AF_UNIX);s.settimeout(10);s.connect('/run/user/1000/limen-windows.sock');s.sendall((sys.argv[1]+'\\n').encode());print(s.recv(1048576).decode())
"""

def vms():
    result=subprocess.run(['pgrep','-fl','limen-vmm hvf-boot'],capture_output=True,text=True)
    return result.stdout.strip()

def preflight(source,output):
    if vms():raise ValueError('a VM is running; the source has not been inspected or cloned')
    if not source.is_absolute() or not (source/'machines/default/runtime.ext4').is_file():raise ValueError('source is not a games application-support root')
    if source==output or source in output.parents or output in source.parents:raise ValueError('source and output must be separate')
    if ROOT/'build/results' not in output.parents:raise ValueError('curator output must be under build/results')
    if shutil.disk_usage('/System/Volumes/Data').free<100*1024**3:raise ValueError('less than 100 GiB free; no clone or VM started')

def check_clone_disk(state,app,log):
    """A copied active-session marker isn't a failed filesystem check.

    Only our disposable clone is changed, and only after offline fsck exit 0.
    Failed checks keep their marker and clone for inspection.
    """
    if vms():raise ValueError('a VM started; clone disk has not been inspected')
    with log.open('wb') as check:
        subprocess.run([str(app/'Contents/Resources/ext4-tools/bin/e2fsck'),'-fn',str(state/'machines/default/runtime.ext4')],stdout=check,stderr=check,check=True)
    marker=state/'machines/default/runtime.ext4.limen-unclean'
    if marker.is_symlink():raise ValueError('unsafe clone session marker')
    if marker.exists():
        marker.unlink()
        (log.parent/'clone-adjustments.json').write_text(json.dumps(dict(copied_session_marker_removed=True,reason='offline read-only fsck exit 0; source marker untouched'))+'\n')

def prepare(games,source,app,package,components,output,seconds=180,resume=False):
    import shader_packages as packages
    source=source.resolve();output=output.resolve();app=app.resolve();package=package.resolve()
    preflight(source,output)
    if output.exists() and not resume:raise ValueError('output exists; use --resume')
    output.mkdir(parents=True,exist_ok=True)
    # The package input is local and exact; no automatic runtime download.
    requirement=json.loads((app/'Contents/Resources/config/runtime-requirement.json').read_bytes())
    runtime=requirement['package_sha256']
    if packages.digest(package)!=runtime:raise ValueError('runtime package differs from the signed app requirement')
    pins=packages.strict_json(components.read_bytes())
    if pins.get('runtime_sha256')!=runtime:raise ValueError('curator component pins differ from runtime')
    catalogue=json.loads(packages.get('/v1/compat'))
    blocked={r['app_id'] for r in catalogue.get('anti_cheat',[]) if r['status']=='blocked'}
    for appid in games:
        if type(appid) is not int or not 0<appid<=0xffffffff or appid==480:raise ValueError('invalid Steam app ID')
        target=output/str(appid);receipt=target/'result.json'
        if receipt.exists() and resume:continue
        target.mkdir(exist_ok=True)
        if appid in blocked:
            receipt.write_text(json.dumps(dict(state='skipped',reason='blocking anti-cheat'))+'\n');continue
        if vms():raise ValueError('another VM started; batch stopped before cloning')
        state=target/'app-state'
        if state.exists():raise ValueError('an unfinished clone needs review before resuming')
        retention=ROOT/'build/results/retention.json'
        kept=json.loads(retention.read_bytes()) if retention.exists() else {'keep':[]}
        claim_name=str(state.relative_to(ROOT/'build/results'))
        kept['keep']=[r for r in kept['keep'] if r['path']!=claim_name]+[dict(path=claim_name,until=(datetime.date.today()+datetime.timedelta(days=7)).isoformat(),reason='Unfinished curator clone; inspect failed shutdown/fsck before deleting. Successful batches delete it.')]
        retention.write_text(json.dumps(kept,indent=2)+'\n')
        subprocess.run(['/bin/cp','-cR',str(source),str(state)],check=True)
        # A clone is disposable even if its source is the protected play base.
        (state/'.limen-personal-state').unlink(missing_ok=True)
        preferences=state/'preferences.toml'
        import tomllib
        if tomllib.loads(preferences.read_text()).get('vm',{}).get('shared_folders'):raise ValueError('remove custom shared folders in a separate curator source first; no VM started')
        check_clone_disk(state,app,target/'before-fsck.log')
        # Sharing choices are deliberately not inherited into a curator run.
        now=int(time.time())
        (state/'telemetry-consent.json').write_text(json.dumps(dict(schema_version=1,privacy_version=6,choice='declined',decided_unix_seconds=now)))
        (state/'shader-preferences.json').write_text(json.dumps(dict(privacy_version=6,download=False,sharing={})))
        cached=state/'cache/runtime-downloads';cached.mkdir(parents=True,exist_ok=True)
        subprocess.run(['/bin/cp','-c',str(package),str(cached/('LimenRuntime-5-'+runtime[:16]+'.tar.zst'))],check=True)
        key=state/'DeveloperAccess/id_ed25519'
        if not key.is_file():raise ValueError('source needs developer SSH configured; no sign-in or key setup is automated')
        ssh=['ssh','-p','38722','-i',str(key),'-o','IdentitiesOnly=yes','-o','StrictHostKeyChecking=no','-o','UserKnownHostsFile=/dev/null','-o','ConnectTimeout=5','limen@127.0.0.1']
        def shell(script,timeout=30):
            return subprocess.run(ssh+['python3'],input=script,text=True,capture_output=True,check=True,timeout=timeout).stdout
        def rpc(value):
            if value.get('action')=='launch-steam':value['request_id']=int(time.time()*1000000)
            command=shlex.join(['python3','-c',RPC,json.dumps(value)])
            return json.loads(subprocess.check_output(ssh+[command],stderr=subprocess.DEVNULL,text=True,timeout=20))
        log=(target/'app.log').open('wb')
        child=subprocess.Popen([str(app/'Contents/MacOS/Limen'),'--application-support-root',str(state)],stdout=log,stderr=log,env={k:v for k,v in os.environ.items() if k!='DISPLAY'})
        complete=False;own_vm=None
        try:
            deadline=time.monotonic()+600
            while time.monotonic()<deadline:
                owned=[line for line in vms().splitlines() if str(state/'machines/default/runtime.ext4') in line]
                if owned:own_vm=int(owned[0].split()[0])
                try:
                    if rpc({'action':'list'}).get('steam_launch_supported'):break
                except (OSError,ValueError,subprocess.SubprocessError):pass
                if child.poll() is not None:raise ValueError('curator app exited during setup')
                time.sleep(2)
            else:raise ValueError('curator Steam readiness timed out')
            def inventory():
                return json.loads(shell("from pathlib import Path\nimport json,re\np=Path.home()/'.local/share/Steam/steamapps/appmanifest_%d.acf'\nt=p.read_text()\nm=re.search(r'\\\"buildid\\\"\\s+\\\"([0-9]+)\\\"',t,re.I)\nprint(json.dumps(m[1] if m else None))\n"%appid))
            build=inventory()
            # Normal exit imports completed recordings and retires the raw
            # launch directory. Remember completed names before launch instead
            # of requiring that already-retired launch.json afterwards.
            baseline=json.loads(shell("from pathlib import Path\nimport json\nroot=Path.home()/'build/limen/shaders/v1/steam-%d/kosmickrisp/recordings'\nnames=[p.name for p in root.glob('capture-*')]\nif len(names)>4096:raise ValueError('too many existing captures')\nprint(json.dumps(names))\n"%appid))
            began=time.time();rpc(dict(action='launch-steam',app_id=appid))
            time.sleep(max(10,min(seconds,1800)))
            windows=rpc(dict(action='list')).get('windows',[])
            matching=[w for w in windows if w.get('app_id')=='steam_app_'+str(appid)]
            for window in matching:rpc(dict(action='close',id=window['id']))
            for _ in range(30):
                if not any(w.get('app_id')=='steam_app_'+str(appid) for w in rpc(dict(action='list')).get('windows',[])):break
                time.sleep(1)
            else:
                receipt.write_text(json.dumps(dict(state='skipped',reason='game needs a launcher, sign-in, confirmation or manual exit'))+'\n');continue
            if inventory()!=build:raise ValueError('Steam build changed during capture')
            # Recovery validates and seals exited device stores. Never read a
            # mutable live capture or re-label an older build's recording.
            script="""from pathlib import Path
import json,os,runpy
m=runpy.run_path('/usr/local/bin/limen-shader-cache');m['recover_capture_stores'](dict(os.environ))
root=Path.home()/'build/limen/shaders/v1/steam-APP/kosmickrisp/recordings'
result=[]
baseline=set(BASELINE)
for folder in root.glob('capture-*'):
 try:
  if folder.name in baseline or (folder/'profile.json').stat().st_mtime<BEGAN:continue
  p=json.loads((folder/'profile.json').read_bytes())
  if not folder.name.startswith(p.get('session','')+'-device-'):continue
  engine=p.get('application',{}).get('engine')
  if engine not in ('DXVK','vkd3d','Source2','Quantic Dream Engine'):continue
  if p.get('application',{}).get('name','').lower() in ('launcher.exe','explorer.exe'):continue
  m['validate_recording'](folder/'recording.foz',bound=True)
  result.append(dict(folder=str(folder),engine=engine,bytes=(folder/'recording.foz').stat().st_size))
 except (OSError,ValueError):continue
print(json.dumps(sorted(result,key=lambda r:r['bytes'],reverse=True)))
""".replace('APP',str(appid)).replace('BEGAN',str(began)).replace('BASELINE',repr(baseline))
            captures=json.loads(shell(script,120))
            if not captures:raise ValueError('no closed game capture; launchers and empty runs are not packages')
            selected=captures[0];folder=selected['folder']
            if not re.fullmatch(r'/home/limen/\build/limen/shaders/v1/steam-[0-9]+/kosmickrisp/recordings/capture-[a-f0-9]{32}-device-[0-9]+-[0-9]+',folder):raise ValueError('unexpected capture path')
            local=target/'recording';local.mkdir()
            for name in ('profile.json','complete.json','recording.foz'):
                subprocess.run(['scp','-q','-P','38722','-i',str(key),'-o','IdentitiesOnly=yes','-o','StrictHostKeyChecking=no','-o','UserKnownHostsFile=/dev/null',f'limen@{GUEST_HOST}:{folder}/{name}',str(local/name)],check=True,timeout=180)
            packages.scan([local])
            # Real guest replay uses the packaged policy and isolated host
            # converter/Metal workers, never executes recordings on the Mac.
            warm="""import os,runpy,subprocess,sys,tempfile
from pathlib import Path
m=runpy.run_path('/usr/local/bin/limen-shader-cache');e=dict(os.environ,LIMEN_STEAM_TOOL_ROOT='/opt/limen/steam-compat',LIMEN_SHADER_PRECOMPILE='off',LIMEN_FOSSILIZE_PREWARM='1',VN_LIMEN_PIPELINE_CREATE='sync',LIMEN_FOSSILIZE_DEVICE_PROFILE=FOLDER+'/profile.json');m['clear_device_capture'](e)
with tempfile.NamedTemporaryFile() as log:
 result=subprocess.run([sys.executable,'-I','/opt/limen/steam-compat/limen-steam-policy','replay',APP,str(m['exact_replayer'](e)),FOLDER+'/recording.foz'],env=e,stdout=log,stderr=subprocess.STDOUT)
 log.flush()
 verifier=runpy.run_path('/usr/local/bin/limen-prepared-shaders')
 verified=result.returncode==0 and verifier['replay_complete'](Path(log.name),Path(FOLDER)/'recording.foz')
 log.seek(0);print(log.read(16*1024*1024).decode(errors='replace'))
 print('LIMEN_CURATOR_REPLAY_VERIFIED:'+str(verified).lower())
""".replace('FOLDER',repr(folder)).replace('APP',repr(str(appid)))
            transcript=shell(warm,3600)
            (target/'replay.log').write_text(transcript)
            if not transcript.rstrip().endswith('LIMEN_CURATOR_REPLAY_VERIFIED:true'):
                raise ValueError('native replay skipped or failed recorded pipelines; see replay.log')
            profile=packages.strict_json((local/'profile.json').read_bytes());name=profile['application']['name']
            namespace=14695981039346656037
            for c in name.encode():namespace=((namespace^c)*1099511628211)&0xffffffffffffffff
            candidates=list((state/'machines/default/shader-caches/mesa').glob('app-%016x*'%namespace))
            if not candidates:raise ValueError('real replay produced no AIR cache')
            air=max(candidates,key=lambda p:sum(f.stat().st_size for f in p.rglob('*') if f.is_file()))
            shutil.copytree(air/'mesa_shader_cache',target/'air/mesa_shader_cache')
            route={'DXVK':'dxvk-kosmickrisp','vkd3d':'vkd3d-proton-kosmickrisp','Source2':'venus-kosmickrisp','Quantic Dream Engine':'venus-kosmickrisp'}[selected['engine']]
            translator=pins['translator_revisions'][route]
            identity={k:v for k,v in pins.items() if k!='translator_revisions'}
            identity.update(steam_app_id=appid,build_id=build,route=route,translator_revision=translator,device_profile_sha256=packages.digest(local/'profile.json'))
            (target/'key.json').write_bytes(packages.canonical(identity))
            receipt.write_text(json.dumps(dict(state='prepared',build_id=build,route=route,profile=identity['device_profile_sha256'],unattended=True))+'\n');complete=True
        except (ValueError,OSError,subprocess.SubprocessError) as error:
            receipt.write_text(json.dumps(dict(state='skipped',reason=str(error)))+'\n')
        finally:
            # TERM requests the VMM's normal guest shutdown. Never escalate to
            # SIGKILL or repair a disk; leave a failed shutdown for review.
            owned=[line for line in vms().splitlines() if str(state/'machines/default/runtime.ext4') in line]
            if owned:own_vm=int(owned[0].split()[0]);os.kill(own_vm,signal.SIGTERM)
            deadline=time.monotonic()+120
            while any(str(state/'machines/default/runtime.ext4') in line for line in vms().splitlines()) and time.monotonic()<deadline:time.sleep(1)
            if any(str(state/'machines/default/runtime.ext4') in line for line in vms().splitlines()):raise ValueError('owned VM did not shut down; clone retained, batch stopped')
            # AppKit normal termination, no accessibility or app launch query.
            subprocess.run(['swift','-e','import AppKit; if let a=NSRunningApplication(processIdentifier: '+str(child.pid)+') { _=a.terminate() }'],check=True,capture_output=True)
            try:child.wait(timeout=30)
            except subprocess.TimeoutExpired:raise ValueError('curator app did not exit; clone retained')
            log.close()
            with (target/'after-fsck.log').open('wb') as check:
                subprocess.run([str(app/'Contents/Resources/ext4-tools/bin/e2fsck'),'-fn',str(state/'machines/default/runtime.ext4')],stdout=check,stderr=check,check=True)
            shutil.rmtree(state)
            kept=json.loads(retention.read_bytes());kept['keep']=[r for r in kept['keep'] if r['path']!=claim_name];retention.write_text(json.dumps(kept,indent=2)+'\n')
        if not complete and not receipt.exists():receipt.write_text(json.dumps(dict(state='skipped',reason='no package produced'))+'\n')
