"""Exercise Steam verbs against a fake Valve session, without Wine or an account."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest
from tools.guest_test_env import protect_guest_tests

protect_guest_tests()
import shutil
import platform
import json
import hashlib

ROOT = Path(__file__).resolve().parents[2]


class SteamCompatRoutingTests(unittest.TestCase):
    def test_real_tool_chain_keeps_dxmt_for_launcher_child_and_restores_lane(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            tool = root / 'tool'
            tool.mkdir()
            valve = root / 'valve'
            valve.mkdir()
            neptune = root / 'neptune'
            hashes = []
            for arch in ('aarch64-windows', 'i386-windows'):
                directory = neptune / arch
                directory.mkdir(parents=True)
                for name in ('d3d11', 'dxgi', 'nptunix'):
                    payload = b'Neptune ' + name.encode()
                    if name == 'nptunix':
                        payload = bytes(0x40) + b'Wine builtin DLL' + payload
                    (directory / (name+'.dll')).write_bytes(payload)
                    hashes.append(hashlib.sha256(payload).hexdigest()+'  '+arch+'/'+name+'.dll')
            (neptune / 'artifacts.sha256').write_text('\n'.join(hashes)+'\n')
            cmdline = root / 'cmdline'
            cmdline.write_text('limen.desktop_profile=opengl-virgl limen.vulkan_lane=moltenvk '
                               'limen.api_profile_d3d11=dxvk-moltenvk\n')
            settings = root / 'settings'
            settings.write_text('LIMEN_VULKAN_LANE=kosmickrisp\n')
            routes = root / 'titles.json'
            profiles = dict.fromkeys(('LIMEN_API_'+api+'_PROFILE' for api in
                                     ('VULKAN', 'OPENGL', 'D3D8', 'D3D9', 'D3D10', 'D3D11', 'D3D12')), '')
            profiles['LIMEN_API_D3D11_PROFILE'] = 'dxmt'
            profiles['LIMEN_API_D3D10_PROFILE'] = 'dxvk-kosmickrisp'
            from tools.tests.test_title_routes import snapshot_v3
            routes.write_text(json.dumps(snapshot_v3(profiles)))
            for name in ('limen-steam-policy', 'limen-title-routes', 'proton-run',
                         'graphics-profile-env', 'limen-pe-apis', 'limen-proton-steam', 'limen-game-diagnostics'):
                source = (ROOT / 'guest/runtime' / name).read_text()
                source = (source.replace('/proc/cmdline', str(cmdline))
                          .replace('/mnt/mac/Shared/LimenSettings/graphics-routes.env', str(settings))
                          .replace('/mnt/mac/Shared/LimenSettings/graphics-title-routes.json', str(routes))
                          .replace('/mnt/mac/Shared/LimenLogs', str(root / 'logs'))
                          .replace('/mnt/mac/Shared/LimenControl', str(root / 'logs'))
                          .replace('/opt/limen/proton', str(valve))
                          .replace('/opt/limen/neptune', str(neptune))
                          .replace('os.path.ismount(share.parent)', 'True')
                          .replace('os.path.ismount(SHARE.parent)', 'True')
                          .replace("environment['PATH'] = '/usr/local/bin:/usr/bin:/bin'",
                                   "environment['PATH'] = " + repr(str(root)+os.pathsep+os.environ['PATH'])))
                (tool / name).write_text(source)
                (tool / name).chmod(0o755)
            shutil.copyfile(ROOT / 'config/steam-runtime-packages.json',
                            tool / 'steam-runtime-packages.json')
            shutil.copyfile(ROOT / 'config/online-multiplayer.toml', tool / 'online-multiplayer.toml')
            shutil.copyfile(ROOT / 'guest/runtime/steam-compat/proton', tool / 'proton')
            (tool / 'proton').chmod(0o755)
            # readlink -f/sha256sum exist in the guest; make the fixture portable
            # on macOS without writing its /opt or /usr/local namespaces.
            (root / 'readlink').write_text('#!/usr/bin/env python3\nimport os,sys\nprint(os.path.realpath(sys.argv[-1]))\n')
            (root / 'readlink').chmod(0o755)
            (root / 'flock').write_text('#!/usr/bin/env python3\nimport fcntl,sys\nfcntl.flock(int(sys.argv[-1]), fcntl.LOCK_SH | fcntl.LOCK_NB)\n')
            (root / 'flock').chmod(0o755)
            (valve / 'proton').write_text('''import os,sys,subprocess,json
from pathlib import Path
class Proton:
 def __init__(self,path): self.wineserver_bin='wineserver'
 def arch_pe_dir(self,family,wow64): return str(Path(__file__).parent/'files/lib'/family/('i386-windows' if wow64 else 'aarch64-windows'))
 def cleanup_legacy_dist(self): pass
 def do_steampipe_fixups(self): pass
 def missing_default_prefix(self): return False
class CompatData:
 def __init__(self,path):
  self.prefix_dir=path+'/pfx/'
  for namespace in ('system32','syswow64'):
   directory=Path(self.prefix_dir)/'drive_c/windows'/namespace
   directory.mkdir(parents=True,exist_ok=True)
   for dll in ('d3d11','dxgi'):
    shared=Path(__file__).with_name(dll+'.dll')
    shared.write_text('cached DXVK')
    (directory/(dll+'.dll')).symlink_to(shared)
class Session:
 def __init__(self): self.env=dict(os.environ); self.compat_config={'wined3d'}
 def init_wine(self): pass
 def init_session(self,update):
  self.setup_logging(append_forever=False)
  self.env['WINEDLLOVERRIDES']+=';d3d10core=n;d3d11=n;dxgi=n'
 def run(self):
  child='import os,json; print("CHILD="+json.dumps({k:os.environ.get(k) for k in ("WINEDLLOVERRIDES","LIMEN_COMPOSED_D3D11","VN_LIMEN_HOST_LANE")}))'
  return subprocess.call([sys.executable,'-c',child],env=self.env)
def setup_game_dir_drive(): pass
def setup_steam_dir_drive(): pass
''')
            for arch in ('aarch64-windows', 'i386-windows'):
                directory = valve / 'files/lib/wine/dxvk' / arch
                directory.mkdir(parents=True)
                for name in ('d3d8', 'd3d9', 'dxgi', 'd3d11', 'd3d10core'):
                    (directory / (name+'.dll')).write_bytes(b'fixture DXVK')
                directory = valve / 'files/lib/wine' / arch
                directory.mkdir(parents=True)
                for name in ('d3d10', 'd3d10_1', 'd3d10core', 'd3d11', 'dxgi'):
                    (directory / (name+'.dll')).write_bytes(b'fixture Wine')
            program = root / 'Launcher.exe'
            program.touch()
            result = subprocess.run([str(tool / 'proton'), 'run', str(program)],
                env={'PATH': str(root)+os.pathsep+os.environ['PATH'], 'HOME': temporary,
                     'SteamAppId': '230410', 'STEAM_COMPAT_DATA_PATH': str(root / 'prefix'),
                     'STEAM_COMPAT_CLIENT_INSTALL_PATH': str(root / 'Steam'),
                     'LIMEN_VULKAN_LANE': 'moltenvk', 'LIMEN_API_D3D11_PROFILE': 'dxvk-moltenvk'},
                capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout+result.stderr)
            child = json.loads(next(line[6:] for line in result.stdout.splitlines() if line.startswith('CHILD=')))
            self.assertEqual(child['LIMEN_COMPOSED_D3D11'], 'dxmt')
            self.assertEqual(child['VN_LIMEN_HOST_LANE'], 'kosmickrisp')
            self.assertIn('nptunix=b', child['WINEDLLOVERRIDES'])
            self.assertIn('dxgi,d3d11,d3d10core,d3d10,d3d10_1=n,b', child['WINEDLLOVERRIDES'])
            for namespace in ('system32', 'syswow64'):
                self.assertEqual((root / 'prefix/pfx/drive_c/windows' / namespace / 'd3d11.dll').read_bytes(), b'Neptune d3d11')
                self.assertFalse((root / 'prefix/pfx/drive_c/windows' / namespace / 'd3d11.dll').is_symlink())
                routes_dir = root / 'prefix/pfx/drive_c/windows/limen'
                for name in ('dxgi', 'd3d11', 'd3d10core'):
                    self.assertEqual((routes_dir / 'dxvk' / namespace / (name+'.dll')).read_bytes(), b'fixture DXVK')
                for name in ('d3d10', 'd3d10_1'):
                    self.assertEqual((routes_dir / 'dxvk' / namespace / (name+'.dll')).read_bytes(), b'fixture Wine')
                for name in ('dxgi', 'd3d11'):
                    self.assertEqual((routes_dir / 'dxmt' / namespace / (name+'.dll')).read_bytes(), ('Neptune '+name).encode())
                self.assertFalse((routes_dir / 'dxmt' / namespace / 'd3d10core.dll').exists())
            route_dxgi = routes_dir / 'dxvk/system32/dxgi.dll'
            before_inode = route_dxgi.stat().st_ino
            sentinel = root / 'unrelated.dll'
            sentinel.write_bytes(b'do not overwrite')
            route_d3d11 = routes_dir / 'dxvk/system32/d3d11.dll'
            route_d3d11.unlink()
            route_d3d11.symlink_to(sentinel)
            repeated = subprocess.run(['sh', '-ec', '. "$1"; limen_install_d3d_routes',
                'route-install', str(tool / 'graphics-profile-env')],
                env=dict(PATH=os.environ['PATH'], LIMEN_GRAPHICS_PROFILE='composed',
                         LIMEN_VULKAN_LANE='kosmickrisp', LIMEN_API_D3D11_PROFILE='dxmt',
                         STEAM_COMPAT_DATA_PATH=str(root / 'prefix')),
                capture_output=True, text=True)
            self.assertEqual(repeated.returncode, 0, repeated.stderr)
            self.assertEqual(route_dxgi.stat().st_ino, before_inode)
            self.assertFalse(route_d3d11.is_symlink())
            self.assertEqual(route_d3d11.read_bytes(), b'fixture DXVK')
            self.assertEqual(sentinel.read_bytes(), b'do not overwrite')
            self.assertEqual((valve / 'd3d11.dll').read_text(), 'cached DXVK')
            self.assertEqual((valve / 'dxgi.dll').read_text(), 'cached DXVK')
            self.assertNotIn('LIMEN_GRAPHICS_ROUTE_DISABLED:d3d10:', result.stderr)
            self.assertNotIn('LIMEN_GRAPHICS_ROUTE_DISABLED', result.stdout)
            for path in (root / 'logs/graphics-routes.log', root / 'logs/proton/steam-230410.log'):
                self.assertIn('d3d10=dxvk:d3d11=dxmt', path.read_text())
                self.assertIn('SteamCompatConfig.wined3d', path.read_text())

    def test_mixed_wined3d_route_replaces_cached_dxvk_and_can_switch_back(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            valve = root / 'proton'
            valve.write_text('''import os
from pathlib import Path
root=Path(os.environ['FIXTURE_ROOT'])
class Proton:
 def __init__(self,path):self.wineserver_bin='wineserver';self.wine_bin='wine-probe'
 def arch_pe_dir(self,family,wow64):return str(root/family/('i386' if wow64 else 'aarch64'))
 def cleanup_legacy_dist(self):pass
 def do_steampipe_fixups(self):pass
 def missing_default_prefix(self):return False
class CompatData:
 def __init__(self,path):self.prefix_dir=str(root/'prefix/pfx')+'/'
class Session:
 def __init__(self):self.env=dict(os.environ)
 def init_wine(self):pass
 def init_session(self,update):
  for arch in ('system32','syswow64'):
   directory=root/'prefix/pfx/drive_c/windows'/arch
   directory.mkdir(parents=True,exist_ok=True)
   if not (directory/'d3d9.dll').exists():(directory/'d3d9.dll').write_bytes(b'cached DXVK')
   (directory/'d3d11.dll').write_bytes(b'cached DXVK')
  self.env['WINEDLLOVERRIDES']+=';d3d9=n;d3d11=n;d3d10core=n;xaudio2_7=n,b'
 def run(self):
  (root/'effective').write_text(self.env['WINEDLLOVERRIDES'])
  return 0
 def run_proc(self,argv,local_env=None):
  assert argv == ['wine-probe','/d3ddriverquery64.exe']
  print('PROBE_RESPONSE')
  return 0
def setup_game_dir_drive():pass
def setup_steam_dir_drive():pass
''')
            for family in ('wine', 'wine/dxvk'):
                for arch in ('aarch64', 'i386'):
                    directory = root / family / arch
                    directory.mkdir(parents=True, exist_ok=True)
                    for module in ('d3d9', 'd3d11'):
                        (directory / (module + '.dll')).write_text(f'{family}-{arch}-{module}')
            adapter = root / 'adapter'
            shutil.copyfile(ROOT / 'guest/runtime/limen-game-diagnostics', root / 'limen-game-diagnostics')
            adapter.write_text((ROOT / 'guest/runtime/limen-proton-steam').read_text()
                              .replace('/opt/limen/proton/proton', str(valve)))
            for mode in ('b', 'n', 'b'):
                result = subprocess.run(['python3', str(adapter), 'run', '/game.exe'],
                    env=dict(os.environ, FIXTURE_ROOT=str(root), STEAM_COMPAT_DATA_PATH=str(root/'prefix'),
                             WINEDLLOVERRIDES=f'd3d9={mode};d3d11=n;d3d10core='), capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                for namespace, arch in (('system32', 'aarch64'), ('syswow64', 'i386')):
                    directory = root / 'prefix/pfx/drive_c/windows' / namespace
                    family = 'wine' if mode == 'b' else 'wine/dxvk'
                    self.assertEqual((directory/'d3d9.dll').read_text(), f'{family}-{arch}-d3d9')
                    self.assertEqual((directory/'d3d11.dll').read_text(), f'wine/dxvk-{arch}-d3d11')
                effective = (root/'effective').read_text()
                self.assertIn('xaudio2_7=n,b', effective)
                self.assertIn(f'd3d9={mode}', effective)
                self.assertIn('d3d10core=', effective)
                self.assertNotIn('d3d10core=n', effective)
                if mode == 'b':
                    self.assertNotIn('d3d9=n', effective)
            probe = subprocess.run(['python3', str(adapter), 'run', '/d3ddriverquery64.exe'],
                env=dict(os.environ, FIXTURE_ROOT=str(root), STEAM_COMPAT_DATA_PATH=str(root/'prefix'),
                         WINEDLLOVERRIDES='d3d11=n', LIMEN_STEAM_DRIVER_PROBE='1'),
                capture_output=True, text=True)
            self.assertEqual(probe.returncode, 0, probe.stderr)
            self.assertEqual(probe.stdout, 'PROBE_RESPONSE\n')
            self.assertIn('LIMEN_GRAPHICS_ROUTE_MODULE:', probe.stderr)
            self.assertIn('LIMEN_STEAM_GAME_EXIT:', probe.stderr)

    @unittest.skipUnless(platform.machine() == 'aarch64' and
                        os.environ.get('LIMEN_DESKTOP_LAUNCHER_TESTS') == '1',
                        'requires disposable ARM64 container; no host /opt writes')
    def test_tool_entry_runs_with_usr_local_helpers_absent(self):
        # Model the boundary the old fixture missed: Steam Runtime's /usr
        # does not contain the guest's launcher scripts. All Limen helpers
        # must resolve inside the selected compatibility tool instead.
        tool = Path('/opt/limen/steam-compat')
        valve = Path('/opt/limen/proton')
        tool.mkdir(parents=True, exist_ok=True)
        valve.mkdir(parents=True, exist_ok=True)
        for name in ('proton-run', 'limen-steam-policy', 'limen-proton-steam', 'limen-title-routes', 'limen-game-diagnostics'):
            shutil.copy2(ROOT / 'guest/runtime' / name, tool / name)
            (tool / name).chmod(0o755)
        shutil.copy2(ROOT / 'config/steam-runtime-packages.json',
                     tool / 'steam-runtime-packages.json')
        shutil.copy2(ROOT / 'config/online-multiplayer.toml', tool / 'online-multiplayer.toml')
        shutil.copy2(ROOT / 'guest/runtime/steam-compat/proton', tool / 'proton')
        (tool / 'proton').chmod(0o755)
        (tool / 'graphics-profile-env').write_text('export WINEDLLOVERRIDES="d3d11=n;dxgi=n"\n')
        (valve / 'proton').write_text('''import os,sys
class Proton:
 def __init__(self,path):self.wineserver_bin='wineserver'
 def arch_pe_dir(self,family,wow64):return '/opt/limen/proton/'+family+('/i386/' if wow64 else '/aarch64/')
 def cleanup_legacy_dist(self):pass
 def do_steampipe_fixups(self):pass
 def missing_default_prefix(self):return False
class CompatData:
 def __init__(self,path):
  self.prefix_dir=path+'/pfx/'
  for arch in ('system32','syswow64'):os.makedirs(self.prefix_dir+'drive_c/windows/'+arch,exist_ok=True)
class Session:
 def __init__(self):self.env=dict(os.environ)
 def init_wine(self):pass
 def init_session(self,update):pass
 def run(self):
  print('TOOL_ROOT='+self.env['LIMEN_STEAM_TOOL_ROOT'],flush=True)
  print('TITLE_ROUTE='+self.env.get('LIMEN_API_D3D11_PROFILE',''),flush=True)
  print('ARGS='+repr(sys.argv[2:]),flush=True)
  return 17
def setup_game_dir_drive():pass
def setup_steam_dir_drive():pass
''')
        for arch in ('aarch64', 'i386'):
            directory = valve / 'wine/dxvk' / arch
            directory.mkdir(parents=True, exist_ok=True)
            for name in ('d3d11.dll', 'dxgi.dll'):
                (directory / name).write_bytes(b'fake DXVK')
        for name in ('proton-run', 'limen-proton-steam', 'limen-pe-apis'):
            Path('/usr/local/bin', name).unlink(missing_ok=True)
        Path('/usr/local/lib/limen/graphics-profile-env').unlink(missing_ok=True)
        routes = Path('/mnt/mac/Shared/LimenSettings/graphics-title-routes.json')
        routes.parent.mkdir(parents=True, exist_ok=True)
        profiles = {'LIMEN_API_' + api + '_PROFILE': '' for api in ('VULKAN', 'OPENGL', 'D3D8', 'D3D9', 'D3D10', 'D3D11', 'D3D12')}
        profiles['LIMEN_API_D3D11_PROFILE'] = 'dxvk-moltenvk'
        snapshot = dict(schema_version=1, profiles=profiles,
                        titles={'123': {'profiles': dict(profiles, LIMEN_API_D3D11_PROFILE='dxvk-kosmickrisp')}})
        routes.write_text(json.dumps(snapshot))
        with tempfile.TemporaryDirectory() as directory:
            game = Path(directory) / 'game.exe'
            game.write_bytes(b'fixture')
            result = subprocess.run([str(tool / 'proton'), 'run', str(game), 'space argument'],
                env=dict(os.environ, HOME=directory, STEAM_COMPAT_DATA_PATH=directory+'/prefix',
                         STEAM_COMPAT_CLIENT_INSTALL_PATH=directory+'/Steam', SteamAppId='123'),
                capture_output=True, text=True)
            self.assertEqual(result.returncode, 17, result.stderr)
            self.assertIn('TOOL_ROOT=/opt/limen/steam-compat', result.stdout)
            self.assertIn('TITLE_ROUTE=dxvk-kosmickrisp', result.stdout)
            self.assertIn('LIMEN_TITLE_ROUTE:app_id=123:source=title', result.stderr)
            self.assertIn("'space argument'", result.stdout)
            self.assertIn('LIMEN_STEAM_GAME_EXIT:appid=123:status=17', result.stdout)
            snapshot['titles'].clear()
            routes.write_text(json.dumps(snapshot))
            reverted = subprocess.run([str(tool / 'proton'), 'run', str(game)],
                env=dict(os.environ, HOME=directory, STEAM_COMPAT_DATA_PATH=directory+'/prefix',
                         STEAM_COMPAT_CLIENT_INSTALL_PATH=directory+'/Steam', SteamAppId='123'),
                capture_output=True, text=True)
            self.assertEqual(reverted.returncode, 17, reverted.stderr)
            self.assertIn('TITLE_ROUTE=dxvk-moltenvk', reverted.stdout)

    def test_valve_prefix_update_precedes_dxmt_install_and_verbs_keep_their_semantics(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            trace = root / 'trace'
            valve = root / 'proton'
            valve.write_text('''import os,sys
def record(text):
 with open(os.environ['TRACE'],'a') as f:f.write(text+'\\n')
class Proton:
 def __init__(self,path):self.wineserver_bin='wineserver'
 def arch_pe_dir(self,family,wow64):return os.environ['FIXTURE_ROOT']+'/'+family+('/i386/' if wow64 else '/aarch64/')
 def cleanup_legacy_dist(self):pass
 def do_steampipe_fixups(self):pass
 def missing_default_prefix(self):return False
class CompatData:
 def __init__(self,path):
  record('prefix='+path)
  self.prefix_dir=os.environ['FIXTURE_ROOT']+'/prefix/pfx/'
  for arch in ('system32','syswow64'):os.makedirs(self.prefix_dir+'drive_c/windows/'+arch,exist_ok=True)
class Session:
 def __init__(self):self.env=dict(os.environ)
 def init_wine(self):pass
 def init_session(self,update):record('update='+str(update))
 def run_proc(self,args,local_env=None):record('proc='+repr(args))
 def run(self):
  record('args='+repr(sys.argv[2:]))
  record('dlls='+self.env['WINEDLLOVERRIDES'])
  return 17
def setup_game_dir_drive():record('game-drive')
def setup_steam_dir_drive():record('steam-drive')
''')
            for arch in ('aarch64', 'i386'):
                directory = root / 'wine/dxvk' / arch
                directory.mkdir(parents=True)
                (directory / 'd3d9.dll').write_bytes(b'fake DXVK')
            profile = root / 'profile'
            profile.write_text('limen_install_dxmt_prefix() { echo install >> "$TRACE"; }\n')
            adapter = root / 'adapter'
            shutil.copyfile(ROOT / 'guest/runtime/limen-game-diagnostics', root / 'limen-game-diagnostics')
            adapter.write_text((ROOT / 'guest/runtime/limen-proton-steam').read_text()
                              .replace('/opt/limen/proton/proton', str(valve))
                              .replace('/usr/local/lib/limen/graphics-profile-env', str(profile)))
            for verb in ('run', 'waitforexitandrun'):
                trace.write_text('')
                result = subprocess.run(['python3', str(adapter), verb, '/game.exe', 'space argument'],
                    env=dict(os.environ, TRACE=str(trace), FIXTURE_ROOT=str(root), STEAM_COMPAT_DATA_PATH='/steam/compatdata/123',
                             LIMEN_GRAPHICS_PROFILE='composed', LIMEN_COMPOSED_D3D11='dxmt',
                             LIMEN_COMPOSED_DXMT_OVERRIDES='d3d9,d3d11,dxgi=n;nptunix=b'), capture_output=True, text=True)
                self.assertEqual(result.returncode, 17, result.stderr)
                lines = trace.read_text().splitlines()
                self.assertEqual(lines[:3], ['prefix=/steam/compatdata/123', 'update=True', 'install'])
                self.assertIn("args=['/game.exe', 'space argument']", lines)
                self.assertIn('dlls=d3d9,d3d11,dxgi=n;nptunix=b;winedbg.exe=d', lines)
                if verb == 'run':
                    self.assertIn('game-drive', lines)
                    self.assertIn('steam-drive', lines)
                else:
                    self.assertIn("proc=['wineserver', '-w']", lines)
