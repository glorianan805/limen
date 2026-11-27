"""CPU-only boundaries for the prepared-shader guest and curator inputs."""
from pathlib import Path
import datetime
import hashlib
import json
import runpy
import struct
import tempfile
import unittest
from unittest import mock
import shader_packages
import shader_prepare

ROOT=Path(__file__).resolve().parents[2]
GUEST=runpy.run_path(str(ROOT/'guest/runtime/limen-prepared-shaders'))

class PreparedShaders(unittest.TestCase):
    def test_zero_exit_with_skipped_pipelines_cannot_be_ready(self):
        import types
        checker=GUEST['replay_complete']
        helper=runpy.run_path(str(ROOT/'guest/runtime/limen-shader-cache'))
        with tempfile.TemporaryDirectory() as t:
            root=Path(t);recording=root/'recording.foz';log=root/'replay.log'
            data=bytearray(b'\x81FOSSILIZEDB\0\0\0\x06')
            for tag in (0,6,7):
                data.extend(f'{tag:024x}{1:016x}'.encode()+struct.pack('<4I',2,1,0,2)+b'{}')
            recording.write_bytes(data)
            native='Fossilize INFO:   graphics pipelines: 1\nFossilize INFO:   compute pipelines: 1\n'
            with mock.patch.dict(checker.__globals__,runpy=types.SimpleNamespace(run_path=lambda _:helper)):
                log.write_text(native);self.assertTrue(checker(log,recording))
                log.write_text(native.replace('graphics pipelines: 1','graphics pipelines: 0'))
                self.assertFalse(checker(log,recording))
                log.write_text(native+'Fossilize ERROR: shader rejected\n')
                self.assertFalse(checker(log,recording))

    def test_login_uses_current_response_not_cached_identity(self):
        with tempfile.TemporaryDirectory() as t:
            path=Path(t)/'connection.log'
            stamp=datetime.datetime(2026,11,3,12).timestamp()
            path.write_text("[2026-11-02 12:00:00] RecvMsgClientLogOnResponse() : 'OK'\n[2026-11-03 12:00:00] remembered account\n")
            self.assertIsNone(GUEST['steam_signed_in'](path,stamp-1))
            with path.open('a') as f:f.write("[2026-11-03 12:00:00] RecvMsgClientLogOnResponse() : 'OK'\n")
            self.assertIs(GUEST['steam_signed_in'](path,stamp-1),True)
            with path.open('a') as f:f.write("[2026-11-03 12:00:01] RecvMsgClientLogOnResponse() : 'Invalid Password'\n")
            self.assertIs(GUEST['steam_signed_in'](path,stamp-1),False)

    def test_saved_route_error_cannot_fall_back_to_global(self):
        with tempfile.TemporaryDirectory() as t:
            path=Path(t)/'routes.json'
            profiles={"LIMEN_API_D3D12_PROFILE":"vkd3d-proton-kosmickrisp"}
            path.write_text(json.dumps(dict(profiles=profiles,titles={})))
            with mock.patch.dict(GUEST['route_matches'].__globals__,SETTINGS=path):
                self.assertTrue(GUEST['route_matches'](570,'vkd3d-proton-kosmickrisp'))
                path.write_text(json.dumps(dict(profiles=profiles,titles={'570':{'error':'unavailable'}})))
                self.assertFalse(GUEST['route_matches'](570,'vkd3d-proton-kosmickrisp'))

    def fresh_cache(self):
        return mock.patch.dict(GUEST['builds'].__globals__,_CACHE=dict(discovery=None,libraries=None,manifests={},records={},sessions=None,signed=None,published={}))

    def test_unchanged_manifests_are_not_reread_and_discovery_loads_once(self):
        import types
        real=runpy.run_path(str(ROOT/'guest/runtime/limen-app-discovery'))
        loads=[];scans=[];reads=[]
        def steam_directories(home):
            scans.append(home);return real['steam_directories'](home)
        def run_path(path):
            loads.append(path);return dict(real,steam_directories=steam_directories)
        original=Path.read_text
        def read_text(path,*args,**kwargs):
            reads.append(path.name);return original(path,*args,**kwargs)
        def manifest(app,build):
            return f'"AppState"\n{{\n\t"appid"\t\t"{app}"\n\t"StateFlags"\t\t"4"\n\t"buildid"\t\t"{build}"\n}}\n'
        with tempfile.TemporaryDirectory() as t, self.fresh_cache():
            home=Path(t);apps=home/'.local/share/Steam/steamapps';apps.mkdir(parents=True)
            (apps/'libraryfolders.vdf').write_text(f'"libraryfolders"\n{{\n\t"0"\n\t{{\n\t\t"path"\t\t"{apps.parent}"\n\t}}\n}}\n')
            (apps/'appmanifest_570.acf').write_text(manifest(570,1))
            (apps/'appmanifest_480.acf').write_text(manifest(480,7))
            with mock.patch.dict(GUEST['builds'].__globals__,runpy=types.SimpleNamespace(run_path=run_path)), \
                    mock.patch.object(Path,'home',return_value=home), mock.patch.object(Path,'read_text',read_text):
                builds=GUEST['builds']
                self.assertEqual(builds(),dict(schema_version=1,games={'570':'1'}))
                self.assertEqual(sorted(reads),['appmanifest_480.acf','appmanifest_570.acf'])
                reads.clear()
                # Second tick, nothing changed: no manifest or discovery work.
                self.assertEqual(builds(),dict(schema_version=1,games={'570':'1'}))
                self.assertEqual(reads,[]);self.assertEqual(len(scans),1)
                # A changed manifest (different size) and a new one are picked up alone.
                (apps/'appmanifest_570.acf').write_text(manifest(570,12))
                (apps/'appmanifest_10.acf').write_text(manifest(10,3))
                self.assertEqual(builds(),dict(schema_version=1,games={'570':'12','10':'3'}))
                self.assertEqual(sorted(reads),['appmanifest_10.acf','appmanifest_570.acf'])
                reads.clear()
                # A removed manifest leaves the result and the cache.
                (apps/'appmanifest_10.acf').unlink()
                self.assertEqual(builds(),dict(schema_version=1,games={'570':'12'}))
                self.assertEqual(reads,[])
                self.assertNotIn(str(apps/'appmanifest_10.acf'),GUEST['builds'].__globals__['_CACHE']['manifests'])
                # libraryfolders.vdf changes re-run discovery; the module itself loads once.
                (apps/'libraryfolders.vdf').write_text((apps/'libraryfolders.vdf').read_text()+'\n')
                builds()
                self.assertEqual(len(scans),2);self.assertEqual(len(loads),1)

    def test_unchanged_session_records_are_not_reread(self):
        import os,time
        reads=[]
        real=GUEST['read']
        def read(path,maximum=65536):
            reads.append(path.name);return real(path,maximum)
        def record(path,**fields):
            temporary=path.with_name('.'+path.name+'.tmp')
            temporary.write_text(json.dumps(dict(schema_version=1,**fields)));os.replace(temporary,path)
        with tempfile.TemporaryDirectory() as t, self.fresh_cache():
            sessions=Path(t)/'sessions';sessions.mkdir()
            now=time.time()
            record(sessions/('a'*32+'.json'),started_unix_seconds=now,status='clean_exit')
            record(sessions/('b'*32+'.json'),started_unix_seconds=1,game_exited=False)
            (sessions/('a'*32+'.1.0.present.json')).write_text('{"schema_version":1}')
            with mock.patch.dict(GUEST['active_game'].__globals__,SESSIONS=sessions,read=read):
                active=GUEST['active_game']
                self.assertFalse(active())
                self.assertEqual(sorted(reads),['a'*32+'.json','b'*32+'.json'])
                reads.clear()
                self.assertFalse(active());self.assertEqual(reads,[])
                # A new current-boot record is the only file read.
                record(sessions/('c'*32+'.json'),started_unix_seconds=now,game_exited=False)
                self.assertTrue(active());self.assertEqual(reads,['c'*32+'.json'])
                reads.clear()
                self.assertTrue(active());self.assertEqual(reads,[])
                # Present snapshots churn during play but are never parsed.
                (sessions/('c'*32+'.2.0.present.json')).write_text('{"schema_version":1}')
                self.assertTrue(active());self.assertEqual(reads,[])
                # The writer's atomic replace marks the exit.
                record(sessions/('c'*32+'.json'),started_unix_seconds=now,game_exited=True)
                self.assertFalse(active());self.assertEqual(reads,['c'*32+'.json'])
                reads.clear()
                # In-place edits do not move the directory; the periodic recheck still finds them.
                path=sessions/('a'*32+'.json')
                path.write_text(json.dumps(dict(schema_version=1,started_unix_seconds=now))+' ')
                self.assertFalse(active());self.assertEqual(reads,[])
                with mock.patch.dict(GUEST['active_game'].__globals__,RECHECK_SECONDS=0):
                    self.assertTrue(active());self.assertEqual(reads,['a'*32+'.json'])
                # Malformed records are inactive, never fatal to the service.
                record(sessions/('d'*32+'.json'));(sessions/('d'*32+'.json')).write_text('[1]')
                path.unlink()
                self.assertFalse(active())
            with mock.patch.dict(GUEST['active_game'].__globals__,SESSIONS=Path(t)/'missing'):
                self.assertFalse(GUEST['active_game']())

    def test_handoffs_and_inputs_are_reused_until_they_change(self):
        writes=[];real=GUEST['write']
        def write(path,value):
            writes.append(path.name);real(path,value)
        with tempfile.TemporaryDirectory() as t, self.fresh_cache():
            root=Path(t)
            with mock.patch.dict(GUEST['publish'].__globals__,ROOT=root,write=write):
                publish=GUEST['publish']
                publish('builds.json',dict(games={}));publish('builds.json',dict(games={}))
                self.assertEqual(writes,['builds.json'])
                publish('builds.json',dict(games={'570':'1'}))
                self.assertEqual(json.loads((root/'builds.json').read_text()),dict(games={'570':'1'}))
                with mock.patch.dict(GUEST['publish'].__globals__,RECHECK_SECONDS=0):
                    publish('builds.json',dict(games={'570':'1'}))
                self.assertEqual(writes,['builds.json']*3)
            preferences=root/'preferences.json';preferences.write_text('{"download":true}')
            calls=[];real_read=GUEST['read']
            def read(path,maximum=65536):
                calls.append(path.name);return real_read(path,maximum)
            with mock.patch.dict(GUEST['enabled'].__globals__,INPUT=root,read=read):
                self.assertTrue(GUEST['enabled']());self.assertTrue(GUEST['enabled']())
                self.assertEqual(calls,['preferences.json'])
                preferences.write_text('{"download":false}')
                self.assertFalse(GUEST['enabled']());self.assertEqual(len(calls),2)
            log=root/'connection.log'
            log.write_text("[2026-11-03 12:00:00] RecvMsgClientLogOnResponse() : 'OK'\n")
            with mock.patch.dict(GUEST['steam_signed_in_cached'].__globals__,steam_signed_in=mock.Mock(wraps=GUEST['steam_signed_in'])) as names:
                cached=GUEST['steam_signed_in_cached']
                self.assertIs(cached(log,0),True);self.assertIs(cached(log,0),True)
                self.assertEqual(names['steam_signed_in'].call_count,1)
                with log.open('a') as f:f.write("[2026-11-03 12:00:01] RecvMsgClientLogOnResponse() : 'Invalid Password'\n")
                self.assertIs(cached(log,0),False);self.assertEqual(names['steam_signed_in'].call_count,2)

    def test_poll_interval_backs_off_unless_a_replay_could_need_pausing(self):
        step=GUEST['next_interval']
        interval=2;seen=[]
        for _ in range(5):interval=step(interval,False,False);seen.append(interval)
        self.assertEqual(seen,[4,8,15,15,15])
        self.assertEqual(step(15,True,False),2)
        self.assertEqual(step(15,False,True),2)

    def test_running_vm_blocks_before_source_is_inspected(self):
        with mock.patch.object(shader_prepare,'vms',return_value='123 unowned VM'):
            with self.assertRaisesRegex(ValueError,'VM is running'):
                shader_prepare.preflight(Path('/does-not-exist'),Path('/also-does-not-exist'))

    def test_quarantine_is_scanned_bound_and_never_published(self):
        with tempfile.TemporaryDirectory() as t:
            root=Path(t);source=root/'input.upload'
            profile=dict(origin='limen-vkCreateDevice-capture-v2',synthetic=False,application={'name':'fixture.exe'})
            bodies=[json.dumps(profile).encode(),json.dumps(dict(origin='limen-fossilize-device-capture-v1',closed=True)).encode()]
            payload=b'{}'
            bodies.append(b'\x81FOSSILIZEDB\0\0\0\x06'+b'0'*40+struct.pack('<4I',len(payload),1,0,len(payload))+payload)
            files=[dict(path=n,size=len(b),sha256=hashlib.sha256(b).hexdigest()) for n,b in zip(('profile.json','complete.json','recording.foz'),bodies)]
            metadata=dict(schema_version=1,steam_app_id=570,build_id='123',route='dxvk-kosmickrisp',profile_sha256=files[0]['sha256'],files=files)
            def write():
                header=json.dumps(metadata).encode();source.write_bytes(b'LMNSUPL1'+struct.pack('<I',len(header))+header+b''.join(bodies))
            write();target=root/'imported'
            shader_packages.import_upload(source,target)
            self.assertTrue(json.loads((target/'quarantine.json').read_bytes())['needs_guest_rebuild'])
            metadata['files'][2]['path']='../../bad';write()
            with self.assertRaises(ValueError):shader_packages.import_upload(source,root/'bad')
            self.assertFalse((root/'bad').exists())

if __name__=='__main__':unittest.main()
