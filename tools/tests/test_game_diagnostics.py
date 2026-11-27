"""Environment composition and bounded pipes; no Wine, games or guest required."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
import contextlib
import io
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import threading
import errno

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'guest/runtime/limen-game-diagnostics'
D = runpy.run_path(str(SCRIPT))


def _pe(machine, sections):
    """A minimal PE header with the given machine and section names."""
    head = bytearray(0x200)
    head[:2] = b'MZ'
    head[0x3c:0x40] = (0x80).to_bytes(4, 'little')
    head[0x80:0x84] = b'PE\0\0'
    head[0x84:0x86] = machine.to_bytes(2, 'little')
    head[0x86:0x88] = len(sections).to_bytes(2, 'little')
    head[0x94:0x96] = (0xe0).to_bytes(2, 'little')
    for index, name in enumerate(sections):
        offset = 0x98 + 0xe0 + 40 * index
        head[offset:offset + len(name)] = name
    return bytes(head)


class X87PrecisionTests(unittest.TestCase):
    def check(self, data, expected):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'program.exe'
            path.write_bytes(data)
            self.assertEqual(D['x87_precision'](str(path)), expected)

    def test_32_bit_delphi_programs_get_full_precision(self):
        # Inno Setup 6 (Delphi 10) and older Delphi/C++Builder layouts.
        self.check(_pe(0x14c, [b'.text', b'.itext', b'.data', b'.idata']), 'full')
        self.check(_pe(0x14c, [b'CODE', b'DATA', b'BSS', b'.idata']), 'full')

    def test_other_programs_keep_reduced_precision(self):
        self.check(_pe(0x14c, [b'.text', b'.rdata', b'.data', b'.rsrc']), 'reduced')
        # 64-bit Delphi copies with SSE.
        self.check(_pe(0x8664, [b'.text', b'.itext', b'.data']), 'reduced')
        self.check(b'not a program', 'reduced')

    def test_a_missing_program_keeps_reduced_precision(self):
        self.assertEqual(D['x87_precision']('/nonexistent/program.exe'), 'reduced')


class GameDiagnosticsTests(unittest.TestCase):
    def test_route_notices_reach_stderr_share_and_later_proton_log(self):
        with tempfile.TemporaryDirectory() as directory:
            share = Path(directory)
            env = {'SteamAppId': '230410', 'PROTON_LOG_DIR': directory}
            message = 'LIMEN_GRAPHICS_ROUTE_DISABLED:d3d10:requested=dxvk-kosmickrisp:actual=disabled:reason=neptune-has-no-d3d10-transport'
            stderr = io.StringIO()
            with contextlib.redirect_stderr(stderr):
                D['route_notice'](message, env, share)
            self.assertIn(message, stderr.getvalue())
            self.assertIn('appid=230410 '+message, (share / 'graphics-routes.log').read_text())
            session = type('Session', (), {'env': env})()
            session_type = type(session)
            logs = D['install_logging'](session_type)
            with patch.dict(os.environ, {'SteamAppId': '230410'}):
                session.setup_logging(append_forever=False)
            logs[0].close()
            self.assertIn(message, (share / 'steam-230410.log').read_text())
            with contextlib.redirect_stderr(io.StringIO()):
                for _ in range(12):
                    D['route_notice']('LIMEN_ROUTE_TEST:'+('x'*8000), env, share)
            self.assertLessEqual((share / 'graphics-routes.log').stat().st_size, D['ROUTE_BYTES'])

    def test_minimal_explicit_log_and_verbose_diagnostic_composition(self):
        for route in ('d3d11,dxgi=n;nptunix=b;d3d10core=', 'd3d11,dxgi=b', 'd3d9=n;dxgi=n'):
            for diagnostic in ('0', '1'):
                for log in ('0', '1', '+fex', '-fex'):
                    with self.subTest(route=route, diagnostic=diagnostic, log=log):
                        env = dict(WINEDLLOVERRIDES=route + ';winedbg.exe=d',
                                   LIMEN_CRASH_DIAGNOSTICS=diagnostic, PROTON_LOG=log)
                        result = D['environment'](env, Path('/MacLogs'))
                        mode = 'b' if diagnostic == '1' else 'd'
                        self.assertEqual(result['WINEDLLOVERRIDES'], route + ';winedbg.exe=' + mode)
                        if diagnostic == '1' or log != '0':
                            self.assertEqual(result['PROTON_LOG_DIR'], '/MacLogs/proton')
                        else:
                            self.assertNotIn('PROTON_LOG_DIR', result)
                        if log == '+fex' and diagnostic == '1':
                            self.assertEqual(result['PROTON_LOG'], '+fex')
        self.assertEqual(D['environment']({'PROTON_LOG': '1', 'PROTON_LOG_DIR': '/explicit'})['PROTON_LOG_DIR'], '/explicit')

    def test_minimal_logs_silence_per_call_translator_output(self):
        # Route setup adds +loaddll before the adapter runs; fixme-all must still apply.
        for before, after in (({}, 'fixme-all'), ({'WINEDEBUG': '+loaddll'}, '+loaddll,fixme-all'),
                              ({'WINEDEBUG': '+loaddll,-fex'}, '+loaddll,-fex,fixme-all'),
                              ({'WINEDEBUG': '-all'}, '-all'), ({'WINEDEBUG': '+fixme'}, '+fixme')):
            with self.subTest(before=before):
                env = D['minimal_log_environment'](dict(before))
                self.assertEqual(env['WINEDEBUG'], after)
                self.assertEqual(env['VKD3D_DEBUG'], 'err')
                self.assertEqual(env['VKD3D_SHADER_DEBUG'], 'err')
                self.assertEqual(env['DXVK_NVAPI_LOG_LEVEL'], 'none')
                self.assertEqual(env['DXVK_LOG_LEVEL'], 'warn')
        explicit = D['minimal_log_environment'](dict(VKD3D_DEBUG='trace', DXVK_LOG_LEVEL='info'))
        self.assertEqual((explicit['VKD3D_DEBUG'], explicit['DXVK_LOG_LEVEL']), ('trace', 'info'))
        # Proton's log mode only uses setdefault, so these values survive it.
        session = dict(D['minimal_log_environment']({'WINEDEBUG': '+loaddll'}))
        for key, value in (('VKD3D_DEBUG', 'warn'), ('VKD3D_SHADER_DEBUG', 'fixme'),
                           ('DXVK_NVAPI_LOG_LEVEL', 'info'), ('DXVK_LOG_LEVEL', 'info')):
            session.setdefault(key, value)
        self.assertEqual(session['VKD3D_DEBUG'], 'err')

    def test_fex_fault_logging_is_silenced_unless_this_launch_asks(self):
        with tempfile.TemporaryDirectory() as directory:
            config = Path(directory) / 'proton-fex-config.json'
            stale = '{"Config": {"SilentLog": "0"}, "ThunksDB": {}}'
            for log, diagnostic, silent in (('0', '0', True), ('-fex', '0', True), ('0', '1', True),
                                            ('1', '0', False), ('+fex', '1', False)):
                with self.subTest(log=log, diagnostic=diagnostic):
                    config.write_text(stale)
                    env = dict(STEAM_COMPAT_DATA_PATH=directory, PROTON_LOG=log,
                               LIMEN_CRASH_DIAGNOSTICS=diagnostic)
                    result = D['environment'](env, Path('/MacLogs'))
                    self.assertEqual(result.get('FEX_SILENTLOG') == '1', silent)
                    saved = D['json'].loads(config.read_text())
                    self.assertEqual(saved['Config']['SilentLog'], '1' if silent else '0')
                    self.assertEqual(saved['ThunksDB'], {})
            config.write_text('not json')
            D['environment'](dict(STEAM_COMPAT_DATA_PATH=directory), Path('/MacLogs'))
            self.assertEqual(config.read_text(), 'not json')

    def test_pipe_drains_after_cap_without_limiting_the_child(self):
        with tempfile.TemporaryDirectory() as directory:
            log = D['CappedLog'](Path(directory) / 'log', limit=4096)
            child = subprocess.run([sys.executable, '-c', 'import os; os.write(1, b"x" * 1000000); print("done")'],
                                   stdout=log.stream, timeout=5)
            log.close()
            self.assertEqual(child.returncode, 0)
            self.assertEqual(log.path.stat().st_size, 4096)
            self.assertIn(b'LIMEN_PROTON_LOG_CAPPED', log.path.read_bytes())

    def test_failed_log_releases_lock_while_discarding_more_child_output(self):
        # Separate opens of one file have independent flock ownership. A failed
        # writer must not keep that lock while it drains a still-running game.
        for operation in ('write', 'flush'):
            with self.subTest(operation=operation), tempfile.TemporaryDirectory() as directory:
                failed = threading.Event()
                first = D['CappedLog'](Path(directory) / 'log')
                output = first.output

                class FullOutput:
                    def fileno(self):
                        return output.fileno()

                    def write(self, block):
                        if operation == 'write':
                            failed.set()
                            raise OSError(errno.ENOSPC, 'diagnostic quota full')
                        return output.write(block)

                    def flush(self):
                        failed.set()
                        raise OSError(errno.ENOSPC, 'diagnostic quota full')

                    def close(self):
                        output.close()

                first.output = FullOutput()
                second = None
                try:
                    first.stream.write('first output\n')
                    first.stream.flush()
                    self.assertTrue(failed.wait(2))
                    second = D['CappedLog'](first.path)
                    child = subprocess.run([sys.executable, '-c',
                        'import os; os.write(1, b"x" * 1000000)'],
                        stdout=second.stream, timeout=3)
                    self.assertEqual(child.returncode, 0)
                    # The original game can continue emitting after the error.
                    child = subprocess.run([sys.executable, '-c',
                        'import os; os.write(1, b"x" * 1000000)'],
                        stdout=first.stream, timeout=3)
                    self.assertEqual(child.returncode, 0)
                finally:
                    first.close()
                    if second:
                        second.close()

    def test_only_this_prefix_debugger_gets_a_limit_and_timeout(self):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            for pid, name, prefix in [(12, 'winedbg.exe', '/game/pfx'), (13, 'game.exe', '/game/pfx'), (14, 'winedbg.exe', '/other/pfx')]:
                process = proc / str(pid)
                process.mkdir()
                (process / 'comm').write_text(name)
                (process / 'environ').write_bytes(('WINEPREFIX=' + prefix).encode() + b'\0')
            watch = D['CrashWatch'].__new__(D['CrashWatch'])
            watch.env, watch.proc, watch.started = {'STEAM_COMPAT_DATA_PATH': '/game'}, proc, {}
            with patch('resource.prlimit', create=True) as limit, patch('subprocess.run') as run:
                self.assertEqual(watch.poll(1), {12})
                self.assertEqual(limit.call_args.args[0], 12)
                self.assertFalse(run.called)
                watch.poll(32)
                self.assertEqual(run.call_count, 1)
                self.assertEqual(run.call_args.kwargs['env']['WINEPREFIX'], '/game/pfx')
                limit.side_effect = PermissionError('stricter pre-existing limit')
                watch.poll(63)
                self.assertEqual(run.call_count, 2)

    def test_prefix_configuration_has_both_views_and_no_dialog(self):
        calls = []
        environments = []
        def record(args, **kwargs):
            calls.append(args)
            environments.append(kwargs['env'])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scratch = root / 'scratch'
            scratch.mkdir()
            with patch('subprocess.run', side_effect=record), \
                 patch('os.path.ismount', return_value=True), \
                 patch('os.statvfs', return_value=SimpleNamespace(f_blocks=D['DUMP_BYTES'], f_frsize=1)):
                D['configure_prefix']('/wine', {'LIMEN_CRASH_DIAGNOSTICS': '0'})
                self.assertFalse(calls)
                D['configure_prefix']('/wine', {'LIMEN_CRASH_DIAGNOSTICS': '1', 'STEAM_COMPAT_DATA_PATH': str(root)}, scratch=scratch)
                self.assertTrue(all(env['WINEPREFIX'] == str(root / 'pfx') for env in environments))
                self.assertTrue(all(env['WINESERVER'] == '/wineserver' for env in environments))
                supplied = {'LIMEN_CRASH_DIAGNOSTICS': '1', 'STEAM_COMPAT_DATA_PATH': str(root),
                            'WINEPREFIX': '/session/pfx', 'WINESERVER': '/session/wineserver'}
                D['configure_prefix']('/wine', supplied, scratch=scratch)
                self.assertEqual(environments[-1], supplied)
            work = Path((root / 'limen-crash-workdir').read_text())
            commands = (work / 'commands.txt').read_text()
            self.assertIn('info reg\nbt\ndisas', commands)
            self.assertIn('minidump "Z:', commands)
            self.assertTrue(commands.endswith('kill\nquit\n'))
        self.assertEqual(len(calls), 12)
        self.assertEqual(sum('/reg:32' in call for call in calls), 6)
        self.assertTrue(any('ShowCrashDialog' in call and '0' in call for call in calls))
        self.assertTrue(any(any(value.startswith('winedbg --file "Z:') and value.endswith(' %ld %ld') for value in call) for call in calls))

    def test_dump_publication_has_byte_and_record_caps(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scratch = root / 'scratch'
            scratch.mkdir()
            watch = D['CrashWatch'].__new__(D['CrashWatch'])
            watch.env, watch.root = {'STEAM_COMPAT_DATA_PATH': str(root)}, root / 'Mac'
            watch.stop = threading.Event()
            watch.worker = SimpleNamespace(join=lambda **kwargs: None)
            watch.poll = lambda now: set()
            with patch.dict(watch.close.__globals__, {'SCRATCH': scratch, 'DUMP_BYTES': 32}):
                for index in range(6):
                    source = scratch / f'crash-{index}'
                    source.mkdir()
                    (source / 'game.mdmp').write_bytes(b'x' * 64)
                    (root / 'limen-crash-workdir').write_text(str(source))
                    watch.close()
                    self.assertFalse(source.exists())
            records = list(watch.root.glob('crash-*'))
            self.assertEqual(len(records), D['RECORDS'])
            self.assertTrue(all((record / 'game.mdmp').stat().st_size == 32 for record in records))

    def test_valve_entry_point_keeps_verb_and_exit_code(self):
        with tempfile.TemporaryDirectory() as directory:
            proton = Path(directory) / 'proton'
            proton.write_text('import sys\nclass Session: pass\nif __name__ == "__main__":\n'
                              ' assert sys.argv[1:] == ["runinprefix", "test.exe"]\n raise SystemExit(7)\n')
            result = subprocess.run([sys.executable, str(SCRIPT), 'proton', str(proton), 'runinprefix', 'test.exe'],
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 7, result.stderr)


if __name__ == '__main__':
    unittest.main()
