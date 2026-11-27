"""Live-session profiling toolkit: log parsing, fps, worker choice, traces, A/B rules,
memory, frames, shader compilation and the standalone kit."""
import argparse
import ast
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_profile_kit  # noqa: E402
import limen_profile as lp  # noqa: E402

FIXTURES = Path(__file__).resolve().parent / 'fixtures/limen_profile'


def display(ms, commits, app='steam_app_1', compositor=578, **extra):
    return dict(compositor_pid=compositor, sample_ms=ms, buffer_commits=commits, app_name=app,
                refresh_millihz=120002, width=1280, height=720, **extra)


class LogParsing(unittest.TestCase):
    def setUp(self):
        self.lines = (FIXTURES / 'session.log').read_text().splitlines()

    def test_real_lines_parse_with_stderr_prefix(self):
        found = lp.events(self.lines)
        self.assertEqual(len(found['LIMEN_DISPLAY_REPORT']), 3)  # the truncated report is skipped
        first = found['LIMEN_DISPLAY_REPORT'][0]
        self.assertEqual((first['sample_ms'], first['buffer_commits'], first['app_name']),
                         (1157768, 40092, 'steam_app_480'))
        workers = [e['worker'] for e in found['LIMEN_KK_ENCODERS']]
        self.assertEqual(workers, [4242, 4243])
        self.assertIn('sites', found['LIMEN_KK_ENCODERS'][0])
        self.assertEqual(found['LIMEN_SHADER_COMPILE'][0]['path'], 'msc')
        self.assertEqual(lp.parse_event('not a limen line'), None)

    def test_fixture_fps_and_worker(self):
        found = lp.events(self.lines)
        fps = lp.fps_from_reports(found['LIMEN_DISPLAY_REPORT'])
        self.assertEqual((fps['frames'], fps['measured_ms'], fps['fps']), (37, 1000, 37.0))
        self.assertEqual(lp.select_game_worker(found['LIMEN_KK_ENCODERS']), 4242)
        summary = lp.encoder_summary(found['LIMEN_KK_ENCODERS'], 4242)
        self.assertAlmostEqual(summary['per_second']['draws'], 316489 / 5.0, places=0)
        self.assertEqual(summary['per_second']['cmd_buffers'], round(3953 / 5.0, 1))

    def test_compile_events(self):
        result = lp.compile_events(self.lines, 4242)
        self.assertEqual(result['shader_compiles'], 1)
        self.assertEqual(result['by_path'], {'msc': 1})
        self.assertEqual(result['pipeline_futures_ended'], 1)

    def test_capture_lines(self):
        started = lp.parse_capture('[stderr] LIMEN_GPU_CAPTURE:worker=42:started=1:path=/a/b:c/w.gputrace')
        self.assertEqual(started, dict(worker=42, started=1, path='/a/b:c/w.gputrace'))
        stopped = lp.parse_capture('LIMEN_GPU_CAPTURE:worker=42:stopped=1:buffers=256:seconds=1.204')
        self.assertEqual((stopped['stopped'], stopped['buffers'], stopped['seconds']), (1, 256, '1.204'))
        trigger = lp.parse_capture('LIMEN_GPU_CAPTURE:worker=7:trigger=/x/gpu-capture/capture-next-7')
        self.assertEqual(trigger['trigger'], '/x/gpu-capture/capture-next-7')
        self.assertIsNone(lp.parse_capture('LIMEN_DISPLAY_REPORT:{}'))


class FramesPerSecond(unittest.TestCase):
    def test_steady(self):
        reports = [display(1000 + 500 * i, 100 + 30 * i) for i in range(5)]
        result = lp.fps_from_reports(reports)
        self.assertEqual((result['fps'], result['intervals'], result['gaps']), (60.0, 4, 0))

    def test_missing_sample_lengthens_one_interval(self):
        reports = [display(0, 0), display(500, 30), display(2500, 150), display(3000, 180)]
        result = lp.fps_from_reports(reports)
        self.assertEqual((result['fps'], result['gaps'], result['measured_ms']), (60.0, 1, 3000))

    def test_stale_baseline_is_dropped(self):
        baseline = [display(0, 0)]
        new = [display(132000 + 500 * i, 9000 + 60 * i) for i in range(5)]
        result = lp.fps_from_reports(lp.window_reports(baseline, new))
        self.assertEqual((result['fps'], result['measured_ms']), (120.0, 2000))
        recent = [display(131500, 8940)]
        self.assertEqual(lp.window_reports(recent, new), recent + new)

    def test_counter_wrap(self):
        top = 2 ** 32 - 10
        result = lp.fps_from_reports([display(0, top), display(1000, 50)])
        self.assertEqual((result['frames'], result['wraps'], result['resets']), (60, 1, 0))

    def test_reset_drops_interval(self):
        reports = [display(0, 5000), display(1000, 5060), display(2000, 3),  # compositor counter reset
                   display(3000, 63), display(100, 70),                     # guest clock went back
                   display(600, 100, compositor=999)]                      # new compositor
        result = lp.fps_from_reports(reports)
        self.assertEqual((result['frames'], result['measured_ms'], result['resets']), (120, 2000, 3))

    def test_malformed_and_empty(self):
        result = lp.fps_from_reports([{'sample_ms': 1}, display(0, 0)])
        self.assertEqual((result['fps'], result['malformed']), (None, 1))
        self.assertIsNone(lp.fps_from_reports([])['fps'])

    def test_app_change_is_flagged(self):
        result = lp.fps_from_reports([display(0, 0, app='a'), display(1000, 60, app='b')])
        self.assertEqual((result['app_changes'], result['app_names']), (1, ['a', 'b']))


class WorkerSelection(unittest.TestCase):
    def test_latest_report_with_most_draws(self):
        reports = [dict(worker=1, draws=900000, cmd_buffers=10), dict(worker=2, draws=5000),
                   dict(worker=1, draws=10), dict(worker=3, draws=40000)]
        self.assertEqual(lp.select_game_worker(reports), 3)
        self.assertEqual(lp.select_game_worker(reports, alive={1, 2}), 2)
        self.assertIsNone(lp.select_game_worker([dict(worker=4, draws=0, cmd_buffers=0)]))
        self.assertIsNone(lp.select_game_worker([]))

    def test_descendants(self):
        table = {1: dict(pid=1, ppid=0), 2: dict(pid=2, ppid=1), 3: dict(pid=3, ppid=2), 4: dict(pid=4, ppid=9)}
        self.assertEqual(sorted(lp.descendants(table, 1)), [2, 3])


class HostHelpers(unittest.TestCase):
    def test_cpu_seconds(self):
        self.assertAlmostEqual(lp.cpu_seconds('25:44.28'), 1544.28)
        self.assertAlmostEqual(lp.cpu_seconds('1:02:03.50'), 3723.5)
        self.assertAlmostEqual(lp.cpu_seconds('2-00:00:01.00'), 172801.0)

    def test_cpu_percent_ignores_reused_pid(self):
        before = {1: dict(cpu_s=10.0, comm='a'), 2: dict(cpu_s=5.0, comm='b')}
        after = {1: dict(cpu_s=12.0, comm='a'), 2: dict(cpu_s=6.0, comm='other'), 3: dict(cpu_s=1, comm='c')}
        self.assertEqual(lp.cpu_percent(before, after, 2.0), {1: 100.0})

    def test_procargs_keeps_spaces(self):
        strings = [b'/x/limen-vmm', b'', b'', b'/x/limen-vmm', b'--disk',
                   b'/Users/limen/Library/Application Support/Limen/machines/default/runtime.ext4',
                   b'A=1', b'LIMEN_KK_METAL_CACHE_DIR=/c', b'']
        argv, env = lp.parse_procargs(struct.pack('i', 3) + b'\0'.join(strings))
        self.assertEqual(argv[1:], ['--disk', '/Users/limen/Library/Application Support/Limen/machines/default/runtime.ext4'])
        self.assertEqual(env, {'A': '1', 'LIMEN_KK_METAL_CACHE_DIR': '/c'})
        self.assertEqual(lp.app_state_from(argv, []), Path('/Users/limen/Library/Application Support/Limen'))
        self.assertEqual(lp.app_state_from([], ['--application-support-root', '/s']), Path('/s'))


class SpillCleanup(unittest.TestCase):
    def test_removes_only_new_unopened_spill(self):
        with tempfile.TemporaryDirectory() as raw:
            temp = Path(raw)
            old = temp / 'instruments_old.ktrace'
            old.write_bytes(b'x')
            with patch.object(lp, 'temp_dirs', return_value={temp}), patch.object(lp, 'run', return_value=''):
                before = lp.spill_entries()
                new_file = temp / 'instrumentsABC.ktrace'
                new_file.write_bytes(b'y' * 10)
                new_dir = temp / 'instruments-spill'
                (new_dir / 'sub').mkdir(parents=True)
                (new_dir / 'sub/a.ktrace').write_bytes(b'z')
                unrelated = temp / 'other.txt'
                unrelated.write_text('keep')
                result = lp.remove_new_spill(before)
            self.assertTrue(old.exists() and unrelated.exists())
            self.assertFalse(new_file.exists() or new_dir.exists())
            self.assertEqual(len(result['removed']), 2)

    def test_keeps_spill_still_open(self):
        with tempfile.TemporaryDirectory() as raw:
            temp = Path(raw)
            with patch.object(lp, 'temp_dirs', return_value={temp}), patch.object(lp, 'run', return_value='123\n'):
                (temp / 'instruments1.ktrace').write_bytes(b'x')
                result = lp.remove_new_spill(set())
            self.assertTrue((temp / 'instruments1.ktrace').exists())
            self.assertEqual(len(result['kept_open']), 1)


class LogCursorRotation(unittest.TestCase):
    def test_reads_only_new_lines_across_rotation(self):
        with tempfile.TemporaryDirectory() as raw:
            session = Path(raw)
            (session / 'output.log').write_text('old 1\nold 2\n')
            cursor = lp.LogCursor(session)
            with (session / 'output.log').open('a') as log:
                log.write('new 1\n')
            (session / 'output.log').rename(session / 'output.1.log')  # app rotation
            (session / 'output.log').write_text('new 2\n')
            self.assertEqual(cursor.read_new(), ['new 1', 'new 2'])
            with (session / 'output.log').open('a') as log:
                log.write('new 3\n')
            self.assertEqual(cursor.read_new(), ['new 3'])
            self.assertFalse(cursor.truncated)
            self.assertEqual(lp.recent_lines(session), ['old 1', 'old 2', 'new 1', 'new 2', 'new 3'])


INTERVALS_XML = '''<?xml version="1.0"?>
<trace-query-result><node><schema name="metal-gpu-intervals">
<col><mnemonic>start</mnemonic></col><col><mnemonic>duration</mnemonic></col>
<col><mnemonic>channel-name</mnemonic></col><col><mnemonic>event-depth</mnemonic></col>
<col><mnemonic>event-label</mnemonic></col><col><mnemonic>process</mnemonic></col>
<col><mnemonic>cmdbuffer-id</mnemonic></col><col><mnemonic>encoder-id</mnemonic></col></schema>
<row><start-time id="1" fmt="0">0</start-time><duration id="2" fmt="2 ms">2000000</duration>
<gpu-channel-name id="3" fmt="Vertex">Vertex</gpu-channel-name><metal-nesting-level id="4" fmt="0">0</metal-nesting-level>
<formatted-label id="5" fmt="GPU Execution"><string id="6" fmt="x">x</string></formatted-label>
<process id="7" fmt="virgl_render_server (42)">42</process>
<metal-command-buffer-id id="8" fmt="0xa">10</metal-command-buffer-id><metal-command-buffer-id id="9" fmt="0xb">11</metal-command-buffer-id></row>
<row><start-time id="10" fmt="1">1000000</start-time><duration ref="2"/><gpu-channel-name id="11" fmt="Fragment">Fragment</gpu-channel-name>
<metal-nesting-level ref="4"/><formatted-label ref="5"/><sentinel/><metal-command-buffer-id ref="8"/><metal-command-buffer-id ref="9"/></row>
<row><start-time ref="10"/><duration id="12" fmt="10 us">10000</duration><gpu-channel-name ref="11"/>
<metal-nesting-level id="13" fmt="1">1</metal-nesting-level><formatted-label ref="5"/><process ref="7"/><sentinel/><sentinel/></row>
<row><start-time id="14" fmt="5">5000000</start-time><duration id="15" fmt="5 ms">5000000</duration><gpu-channel-name id="16" fmt="Compute">Compute</gpu-channel-name>
<metal-nesting-level ref="4"/><formatted-label ref="5"/><process id="17" fmt="WindowServer (417)">417</process><sentinel/><sentinel/></row>
<row><start-time id="18" fmt="8">8000000</start-time><duration ref="2"/><gpu-channel-name id="19" fmt="Compute">Compute</gpu-channel-name>
<metal-nesting-level ref="4"/><formatted-label ref="5"/><process ref="7"/><sentinel/><sentinel/></row>
</node></trace-query-result>
'''


class GpuTraceWithoutXcode(unittest.TestCase):
    def test_refuses_before_touching_the_session(self):
        args = argparse.Namespace(from_xml=None)
        with patch.object(lp, 'xctrace_available', return_value=False), \
                patch.object(lp, 'Session', side_effect=AssertionError('no session needed')):
            with self.assertRaises(SystemExit) as raised:
                lp.cmd_gpu_trace(args)
        self.assertIn('needs Xcode', str(raised.exception))


class GpuIntervals(unittest.TestCase):
    def test_summary(self):
        with tempfile.TemporaryDirectory() as raw:
            path = Path(raw) / 'intervals.xml'
            path.write_text(INTERVALS_XML)
            s = lp.summarize_intervals(path, worker=42, fps=100.0)
        self.assertEqual((s['rows'], s['nested_rows']), (5, 1))
        self.assertEqual(s['owners'], {'worker': 2, 'unattributed': 1})
        self.assertEqual(s['other_processes_ms'], {'WindowServer (417)': 5.0})
        # Window spans all depth-0 rows (0..10 ms); worker+unattributed busy: 0-3 ms and 8-10 ms.
        self.assertEqual((s['window_ms'], s['busy_union_ms'], s['busy_percent']), (10.0, 5.0, 50.0))
        self.assertEqual(s['frames'], 1.0)
        self.assertEqual(s['channels']['Vertex']['accumulated_ms'], 2.0)
        self.assertEqual(s['channels']['Fragment']['buckets'], {'<5ms': [1, 2.0]})
        self.assertEqual(s['channels']['Compute']['ms_per_frame'], 2.0)
        self.assertEqual((s['longest'][0]['at_ms'], s['longest'][0]['channel']), (8.0, 'Compute'))
        vertex = next(item for item in s['longest'] if item['channel'] == 'Vertex')
        self.assertEqual((vertex['owner'], vertex['cmdbuffer'], vertex['encoder']), ('worker', '0xa', '0xb'))
        self.assertIn('CPU', s['hint'])
        self.assertIn('busy union', lp.format_intervals(s))


class GpuTraceCommand(unittest.TestCase):
    """The record/export/summary/cleanup flow, with xctrace replaced by fakes."""

    def test_flow_summarizes_and_removes_spill(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            session_dir, temp, out = root / 'session', root / 'tmp', root / 'out'
            session_dir.mkdir()
            temp.mkdir()
            (session_dir / 'output.log').write_text('')

            class FakeSession:
                def __init__(self, args):
                    self.game_worker, self.session, self.app = 42, session_dir, 1
                    self.display = [display(0, 0)]

                def identity(self, front=None):
                    return dict(frontmost_fraction=front)

            def fake_run(command, **kwargs):
                trace = Path(command[command.index('--output') + 1])
                (trace / 'data').mkdir(parents=True)
                (temp / 'instruments123.ktrace').write_bytes(b'spill')
                with (session_dir / 'output.log').open('a') as log:
                    log.write('[stderr] LIMEN_DISPLAY_REPORT:' + json.dumps(display(1000, 100)) + '\n')
                return subprocess.CompletedProcess(command, 0)

            def fake_export(trace, xml):
                xml.write_text(INTERVALS_XML)
                return 0

            args = argparse.Namespace(
                from_xml=None, worker=None, fps=None, top=5, min_free_gib=1, out=str(out), name=None,
                label='t', keep_xml=False, delete_trace=False, seconds=3.0)
            with patch.object(lp, 'Session', FakeSession), patch.object(lp, 'frontmost', return_value=(1, 'Limen')), \
                    patch.object(lp, 'xctrace_available', return_value=True), \
                    patch.object(lp, 'free_gib', return_value=500.0), patch.object(lp, 'temp_dirs', return_value={temp}), \
                    patch.object(lp, 'run', return_value=''), patch.object(lp.subprocess, 'run', fake_run), \
                    patch.object(lp, 'export_intervals', fake_export), redirect_stdout(io.StringIO()):
                self.assertEqual(lp.cmd_gpu_trace(args), 0)
            result = json.loads((out / 'gpu-trace.json').read_text())
            self.assertEqual(result['fps_during_record']['fps'], 100.0)
            self.assertEqual(result['summary']['busy_percent'], 50.0)
            self.assertEqual(result['summary']['frames'], 1.0)
            self.assertEqual(len(result['spill_cleanup']['removed']), 1)
            self.assertFalse((temp / 'instruments123.ktrace').exists())
            self.assertFalse((out / 'metal-gpu-intervals.xml').exists())
            self.assertTrue((out / 'gpu.trace').exists() and (out / 'gpu-trace-summary.txt').exists())


def sample(**identity):
    base = dict(nice_all_zero=True, nice={}, frontmost_fraction=1.0, guest_app='steam_app_1',
                refresh_millihz=120002, display_size='1280x720', host={'model': 'Mac17,7'},
                power={'source': 'AC Power'}, game_worker_driver=['/a/libvulkan_kosmickrisp.dylib'],
                stack={'Selected stack': 'dxvk-kosmickrisp'}, runtime='r', app_bundle='/A.app',
                game_worker_env={})
    base.update(identity)
    window = dict(cpu=dict(vmm=200.0, game_worker=70.0, compilers=0.0), gpu_contention=[],
                  encoders=dict(per_second={'draws': 60000.0, 'cmd_buffers': 700.0}, heap_peak_kb=10))
    return dict(kind='sample', identity=base, windows=[window, window], settle=None,
                aggregate=dict(fps_median=40.0, fps_min=39.0, fps_max=41.0, gpu_util_mean=90.0,
                               compile_active_windows=0))


class CompareRules(unittest.TestCase):
    def test_like_setups_compare(self):
        self.assertEqual(lp.compare_rules(sample(), sample()), ([], []))

    def test_refusals(self):
        cases = {
            'nice': sample(nice_all_zero=False),
            'frontmost differs': sample(frontmost_fraction=0.0),
            'guest_app differs': sample(guest_app='steam_app_2'),
            'refresh_millihz differs': sample(refresh_millihz=60000),
            'driver differs': sample(game_worker_driver=['/b/libvulkan_kosmickrisp.dylib']),
            'worker_env differs': sample(game_worker_env={'LIMEN_KK_TESS_BATCH': '1'}),
            'frontmost only part': sample(frontmost_fraction=0.5),
        }
        for text, other in cases.items():
            refusals, _ = lp.compare_rules(sample(), other)
            self.assertTrue(any(text in r for r in refusals), (text, refusals))

    def test_worker_env_difference_names_keys(self):
        refusals, _ = lp.compare_rules(sample(game_worker_env={'A': '1', 'B': '2'}),
                                       sample(game_worker_env={'A': '1', 'B': '3'}))
        self.assertEqual(refusals, ["worker_env differs: B: '2' -> '3' (pass --allow worker_env if this is "
                                    "the variable under test)"])
        self.assertEqual(lp.compare_rules(sample(game_worker_env=None), sample(game_worker_env={'A': '1'})), ([], []))

    def test_volatile_env_is_ignored(self):
        self.assertTrue(lp.VOLATILE_ENV.search('LIMEN_HOST_WINDOW_CONTROL_SOCKET'))
        self.assertTrue(lp.VOLATILE_ENV.search('LIMEN_VMM_OWNER_PID'))
        self.assertFalse(lp.VOLATILE_ENV.search('LIMEN_KK_DRAW_SKIP'))

    def test_allowed_variable_under_test_is_a_warning(self):
        other = sample(game_worker_driver=['/b/libvulkan_kosmickrisp.dylib'])
        refusals, warnings = lp.compare_rules(sample(), other, allow={'driver'})
        self.assertEqual(refusals, [])
        self.assertTrue(any('driver differs' in w for w in warnings))

    def test_app_copies_compare_by_content(self):
        def copy(root, driver_hash, app_hash='app1'):
            return sample(app_bundle=f'/{root}.app', app_binary_sha256=app_hash,
                          game_worker_driver=[f'/{root}.app/Contents/Frameworks/libvulkan_kosmickrisp.dylib'],
                          game_worker_driver_sha256={'libvulkan_kosmickrisp.dylib': driver_hash},
                          game_worker_env={'VK_DRIVER_FILES': f'/{root}.app/Contents/Resources/icd.json'})
        self.assertEqual(lp.compare_rules(copy('R14', 'k1'), copy('R15', 'k1')), ([], []))
        refusals, _ = lp.compare_rules(copy('R14', 'k1'), copy('R15', 'k2'))
        self.assertEqual(len(refusals), 1)
        self.assertIn('driver differs', refusals[0])
        refusals, _ = lp.compare_rules(copy('R14', 'k1'), copy('R15', 'k1', 'app2'))
        self.assertTrue(any('app_bundle differs' in r for r in refusals))

    def test_warnings(self):
        other = sample()
        other['aggregate']['compile_active_windows'] = 1
        other['windows'] = other['windows'][:1]
        _, warnings = lp.compare_rules(sample(), other)
        self.assertTrue(any('compilation' in w for w in warnings))
        self.assertTrue(any('one window' in w for w in warnings))

    def test_metric_rows_and_report(self):
        rows = lp.metric_rows(sample())
        self.assertEqual((rows['fps (median)'], rows['draws/s'], rows['VMM CPU %']), (40.0, 60000.0, 200.0))
        text = lp.render_report([(Path('/r/a.json'), dict(sample(), label='A'))], Path('/r'))
        self.assertIn('| `a.json` | A | 2 | 40.0 (39.0-41.0)', text)


GUEST_OUTPUT = r'''@@meta
100
8
5.86 5.58 3.67 3/541 24346
MemTotal:       16351232 kB
MemAvailable:   11267072 kB
@@up0
1000.00 7000.00
@@stat0
5765 (game.exe) R 1 2 3 4 5 6 7 8 9 10 1000 500 0 0
5652 (wineserver) S 1 2 3 4 5 6 7 8 9 10 100 100 0 0
77 (odd) name) S 1 2 3 4 5 6 7 8 9 10 0 0 0 0
@@up1
1002.00 7010.00
@@stat1
5765 (game.exe) R 1 2 3 4 5 6 7 8 9 10 1300 600 0 0
5652 (wineserver) S 1 2 3 4 5 6 7 8 9 10 104 104 0 0
77 (odd) name) S 1 2 3 4 5 6 7 8 9 10 10 0 0 0
@@cmd
5765 S:\steamapps\common\Example Game\game.exe
5652 /opt/limen/proton/files/bin-arm64/wineserver
@@env
@pid 5765
SteamAppId=480
VKD3D_DEBUG=trace
PROTON_LOG=1
WINEDEBUG=+loaddll,-fex
@pid 5652
SteamAppId=480
@@vdf
				"apps"
					"570"
						"LaunchOptions"		"-vulkan"
					"480"
						"LaunchOptions"		"PROTON_LOG=1 VKD3D_DEBUG=trace %command%"
					"10"
						"LaunchOptions"		""
@@end
'''


class GuestParsing(unittest.TestCase):
    def test_parse(self):
        parsed = lp.parse_guest_output(GUEST_OUTPUT)
        self.assertTrue(parsed['complete'])
        self.assertEqual(parsed['cpu'], {5765: 200.0, 5652: 4.0, 77: 5.0})
        self.assertEqual(parsed['names'][77], 'odd) name')
        self.assertEqual(parsed['memory_mib']['MemAvailable'], 11003)
        self.assertEqual(lp.select_game_process(parsed, '480'), 5765)
        self.assertEqual(lp.exe_name(parsed['commands'][5765]), 'game.exe')
        self.assertEqual(parsed['launch_options'], {'570': '-vulkan', '480': 'PROTON_LOG=1 VKD3D_DEBUG=trace %command%'})
        self.assertEqual(lp.debug_findings(parsed['envs'][5765]), ['PROTON_LOG=1', 'VKD3D_DEBUG=trace'])

    def test_limen_defaults_are_not_debug(self):
        env = dict(WINEDEBUG='+loaddll,-fex', PROTON_LOG='-fex', VKD3D_DEBUG='warn', VKD3D_SHADER_DEBUG='fixme',
                   DXVK_LOG_LEVEL='info', DXVK_NVAPI_LOG_LEVEL='info', FEX_SILENTLOG='1',
                   VK_INSTANCE_LAYERS='VK_LAYER_fossilize:VK_LAYER_LIMEN_msc_device_capture')
        self.assertEqual(lp.debug_findings(env), [])
        env.update(VK_INSTANCE_LAYERS='VK_LAYER_KHRONOS_validation', DXVK_HUD='fps', WINEDEBUG='warn+seh,err+all')
        self.assertEqual(sorted(lp.debug_findings(env)),
                         ['DXVK_HUD=fps', 'VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation', 'WINEDEBUG=warn+seh,err+all'])
        self.assertEqual(lp.launch_option_findings('-vulkan -dx11'), [])


# ---------------------------------------------------------------- memory

VM_STAT = """Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                                   %d.
Pages active:                                 100000.
Pages inactive:                                50000.
Pages speculative:                              1000.
Pages wired down:                              40000.
Pages purgeable:                                 500.
"Translation faults":                    19142279219.
File-backed pages:                             60000.
Anonymous pages:                               90000.
Pages stored in compressor:                   %d.
Pages occupied by compressor:                 %d.
Decompressions:                               %d.
Compressions:                                 %d.
Pageins:                                      534590.
Pageouts:                                      11249.
Swapins:                                      %d.
Swapouts:                                     %d.
"""


def host_snapshot(t, free, stored, compressor, decompressions, compressions, swapins, swapouts, swap_used,
                  disk, level=1):
    page, vm = lp.parse_vm_stat(VM_STAT % (free, stored, compressor, decompressions, compressions, swapins, swapouts))
    return dict(t=t, page_size=page, vm=vm, pressure_level=level, free_percent=40,
                swap=dict(total_mib=4096.0, used_mib=swap_used), disk_free_gib=disk,
                gpu=dict(in_use_mib=500.0, allocated_mib=900.0, driver_mib=10.0))


class HostMemory(unittest.TestCase):
    def test_vm_stat_and_swapusage(self):
        page, vm = lp.parse_vm_stat(VM_STAT % (1, 2, 3, 4, 5, 6, 7))
        self.assertEqual(page, 16384)
        self.assertEqual((vm['Pages free'], vm['Translation faults'], vm['Swapouts']), (1, 19142279219, 7))
        self.assertEqual(lp.parse_swapusage('total = 2048.00M  used = 1234.44M  free = 813.56M  (encrypted)'),
                         dict(total_mib=2048.0, used_mib=1234.4, free_mib=813.6))
        self.assertEqual(lp.parse_swapusage('total = 3.00G  used = 512.00K  free = 3.00G')['total_mib'], 3072.0)

    def test_window_summary_and_flags(self):
        snapshots = [host_snapshot(0, 6400, 64000, 32000, 1000, 2000, 0, 0, 1000.0, 7.5),
                     host_snapshot(5, 3200, 70000, 40000, 51000, 4000, 1000, 2000, 1500.0, 6.0, level=2),
                     host_snapshot(10, 4800, 80000, 48000, 101000, 6000, 2000, 4000, 2600.0, 1.3, level=4)]
        host = lp.summarize_host_memory(snapshots, memsize=8 * 1024 ** 3)
        self.assertEqual(host['memsize_gib'], 8.0)
        self.assertEqual(host['rates']['decompressions_per_s'], 10000.0)
        self.assertEqual(host['rates']['swapins_per_s'], 200.0)
        self.assertEqual(host['swap_used_mib']['delta'], 1600.0)
        self.assertEqual(host['compressor_mib']['end'], 750.0)  # 48000 pages * 16 KiB
        self.assertEqual(host['free_mib']['min'], 50.0)
        self.assertEqual(host['pressure'], dict(start='normal', end='critical', worst='critical'))
        self.assertEqual(host['disk_free_gib']['delta'], -6.2)
        problems = ' | '.join(lp.host_memory_problems(host))
        for text in ('swap grew by 1600 MiB', '200 pages/s back from swap', 'pressure reached critical',
                     'only 1.3 GiB free disk', 'free disk fell by 6.2 GiB'):
            self.assertIn(text, problems)
        calm = lp.summarize_host_memory([snapshots[0], dict(snapshots[0], t=10)])
        self.assertEqual(lp.host_memory_problems(calm), ['only 7.5 GiB free disk: macOS swap files grow on this '
                                                         'disk (an 8 GB Mac fell from 7.5 to 1.3 GB free while a '
                                                         'game ran)'])

    def test_rusage_layout(self):
        values = list(range(29))
        values[6], values[7], values[28] = 400 * lp.MIB, 1500 * lp.MIB, 1600 * lp.MIB
        raw = b'u' * 16 + struct.pack('<29Q', *values) + b'\0' * 64
        self.assertEqual(lp.parse_rusage_v4(raw), dict(resident=400 * lp.MIB, footprint=1500 * lp.MIB,
                                                       lifetime_max_footprint=1600 * lp.MIB))

    def test_rusage_of_this_process(self):
        if sys.platform != 'darwin':
            self.skipTest('proc_pid_rusage is macOS only')
        usage = lp.rusage(os.getpid())
        self.assertGreater(usage['footprint'], 0)
        self.assertGreaterEqual(usage['lifetime_max_footprint'], usage['footprint'])

    def test_configured_memory(self):
        argv = ['limen-vmm', 'hvf-boot', '--command-line', 'console=ttyAMA0 limen.graphics_memory_mib=1536 rw',
                '--memory-mib', '4096', '--cpus', '4']
        self.assertEqual(lp.configured_memory(argv), dict(guest_memory_mib=4096, graphics_memory_mib=1536, cpus=4))
        split = ['limen-vmm', '--command-line', 'console=ttyAMA0', 'limen.graphics_memory_mib=1024', '--memory-mib', '3072']
        self.assertEqual(lp.configured_memory(split)['graphics_memory_mib'], 1024)
        self.assertEqual(lp.configured_memory([]), dict(guest_memory_mib=None, graphics_memory_mib=None, cpus=None))

    def test_free_page_reporting(self):
        lines = (FIXTURES / 'pipelines.log').read_text().splitlines()
        before, after = lines[:5], lines[5:]
        result = lp.free_page_reporting(before, after)
        self.assertEqual(result['latest']['returned_bytes'], 1231028224)
        self.assertEqual(result['returned_gib'], 1.15)
        self.assertEqual(result['returned_during_window_gib'], 1.03)
        self.assertNotIn('returned_during_window_gib', lp.free_page_reporting(lines))
        self.assertIsNone(lp.free_page_reporting(['nothing here']))
        refused = lp.free_page_reporting(['LIMEN_FREE_PAGE_REPORTING:refused:hv_vm_unmap failed'])
        self.assertEqual(refused['refused_messages'], ['hv_vm_unmap failed'])

    def test_footprint_summary(self):
        rows = [dict(pid=1, role='vmm', label='VMM'), dict(pid=2, role='renderer', label='renderer a'),
                dict(pid=3, role='renderer', label='renderer b'), dict(pid=4, role='app', label='gone')]

        def usage(mib, peak=None):
            return dict(footprint=mib * lp.MIB, resident=mib * lp.MIB // 2, lifetime_max_footprint=(peak or mib) * lp.MIB)
        samples = [{1: usage(1000), 2: usage(200), 3: usage(50)}, {1: usage(4400, 4500), 2: usage(1500), 3: usage(40)}]
        result = lp.summarize_footprints(rows, samples)
        self.assertEqual([p['pid'] for p in result['processes']], [1, 2, 3])
        vmm = result['processes'][0]
        self.assertEqual((vmm['footprint_mib'], vmm['footprint_delta_mib'], vmm['lifetime_max_footprint_mib']),
                         (4400.0, 3400.0, 4500.0))
        self.assertEqual(result['processes'][2]['window_max_footprint_mib'], 50.0)
        self.assertEqual(result['by_role']['renderer'], dict(footprint_mib=1540.0, resident_mib=770.0, count=2))
        self.assertEqual(result['total_footprint_mib'], 5940.0)

    def test_limen_processes_are_labeled(self):
        table = {10: dict(pid=10, ppid=1, comm='/A/Limen.app/Contents/MacOS/Limen', name='Limen'),
                 11: dict(pid=11, ppid=10, comm='/A/Limen.app/Contents/MacOS/limen-vmm', name='limen-vmm'),
                 12: dict(pid=12, ppid=11, comm='/A/Limen.app/Contents/MacOS/virgl_render_server', name='virgl_render_server'),
                 13: dict(pid=13, ppid=12, comm='/A/Limen.app/Contents/MacOS/virgl_render_server', name='virgl_render_server'),
                 14: dict(pid=14, ppid=13, comm='/A/Limen.app/Contents/MacOS/limen-msc-compile-worker',
                          name='limen-msc-compile-worker'),
                 15: dict(pid=15, ppid=1, comm='/A/Limen.app/Contents/XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service',
                          name='limen-vmm-service'),
                 16: dict(pid=16, ppid=1, comm='/usr/bin/other', name='other')}

        class FakeSession:
            app, vmm, bundle = 10, 11, '/A/Limen.app'

            def __init__(self):
                self.table = table

            def _args(self, pid):
                return (['virgl_render_server', '--worker-context-name', 'limen-lane=kosmickrisp:game.exe'] if pid == 13
                        else ['virgl_render_server']), {}
        rows = {r['pid']: (r['role'], r['label']) for r in lp.limen_processes(FakeSession())}
        self.assertEqual(rows, {10: ('app', 'Limen app'), 11: ('vmm', 'VMM (Linux memory)'),
                                12: ('renderer-server', 'render server'),
                                13: ('renderer', 'renderer limen-lane=kosmickrisp:game.exe'),
                                14: ('compiler', 'shader converter worker'),
                                15: ('xpc', 'limen-vmm-service')})
        self.assertEqual(lp.bundle_of('/A/Limen.app/Contents/MacOS/Limen'), '/A/Limen.app')
        self.assertIsNone(lp.bundle_of('/sbin/launchd'))


class GuestMemory(unittest.TestCase):
    def setUp(self):
        self.parsed = lp.parse_guest_memory((FIXTURES / 'guest-memory.txt').read_text())

    def test_components(self):
        self.assertTrue(self.parsed['complete'])
        guest = lp.guest_memory_breakdown(self.parsed)
        components = {name: item['pss_mib'] for name, item in guest['components'].items()}
        self.assertEqual(components, {'game': 400.0, 'Steam client': 300.0, 'Steam web UI': 200.0,
                                      'Wine/Proton': 105.0, 'desktop': 70.0, 'Limen services': 30.0,
                                      'audio': 10.0, 'other': 1.0})
        self.assertEqual(list(guest['components'])[0], 'game')
        self.assertEqual(guest['components']['game']['swap_pss_mib'], 100.0)
        m = guest['meminfo_mib']
        self.assertEqual((m['total'], m['available'], m['page_cache'], m['kernel'], m['swap_used'], m['zram_ram']),
                         (3918, 300, 2010, 130, 1000, 272))
        self.assertEqual(guest['zram'][0], dict(device='zram0', disksize_mib=5920, stored_mib=1024,
                                                compressed_mib=256, ram_used_mib=272))
        self.assertEqual(guest['graphics_memory_mib'], 2048)
        self.assertEqual(guest['psi']['some']['avg10'], 12.5)
        self.assertEqual(guest['top'][0]['comm'], 'TmForever.exe')

    def test_problems(self):
        problems = ' | '.join(lp.guest_memory_problems(lp.guest_memory_breakdown(self.parsed)))
        self.assertIn('only 300 MiB of 3918 MiB available', problems)
        self.assertIn('compressed 1024 MiB into zram', problems)
        self.assertIn('stalled on memory 12%', problems)
        self.assertNotIn('OOM', problems)

    def test_classification(self):
        cases = {('FEXInterpreter', '/usr/bin/FEXInterpreter /home/limen/.local/share/Steam/ubuntu12_32/steam'): 'Steam client',
                 ('steamwebhelper', '/x/steamwebhelper --type=gpu'): 'Steam web UI',
                 ('game.exe', 'Z:\\\\g\\\\game.exe -dx11'): 'game',
                 ('explorer.exe', 'C:\\\\windows\\\\explorer.exe /desktop'): 'Wine/Proton',
                 ('FEXServer', '/usr/bin/FEXServer'): 'Wine/Proton',
                 ('wireplumber', '/usr/bin/wireplumber'): 'audio',
                 ('waybar', 'waybar -c /etc/limen/waybar'): 'desktop',
                 ('python3', '/usr/bin/python3 /opt/limen/bin/limen-telemetry'): 'Limen services',
                 ('sshd', 'sshd: limen@notty'): 'other'}
        for (comm, command), expected in cases.items():
            self.assertEqual(lp.guest_component(comm, command), expected, comm)


class MemoryCommand(unittest.TestCase):
    def test_flow_with_fakes(self):
        snapshots = iter([host_snapshot(0, 6400, 64000, 32000, 0, 0, 0, 0, 1000.0, 50.0),
                          host_snapshot(2, 6400, 64000, 32000, 2000, 0, 0, 0, 1100.0, 50.0)])
        with tempfile.TemporaryDirectory() as raw:
            session_dir = Path(raw)
            (session_dir / 'output.log').write_text('')

            class FakeSession:
                warnings, session, vmm = [], session_dir, 11
                vmm_argv = ['limen-vmm', '--memory-mib', '4096', '--cpus', '4', '--command-line', 'rw']
                lines = ['LIMEN_FREE_PAGE_REPORTING:reports=1:reported_bytes=1073741824:returned_bytes=1073741824:refused_bytes=0']

                def identity(self):
                    return dict(host={'model': 'Mac14,2'}, guest_app='steam_app_11020')

            def guest(session, remote, script, timeout=60):
                self.assertIn('smaps_rollup', script)
                return (FIXTURES / 'guest-memory.txt').read_text()
            args = argparse.Namespace(seconds=0.0, interval=1.0, no_guest=False, label='air',
                                      json=str(session_dir / 'memory.json'))
            with patch.object(lp, 'optional_session', return_value=(FakeSession(), None)), \
                    patch.object(lp, 'host_memory_snapshot', side_effect=lambda: next(snapshots)), \
                    patch.object(lp, 'limen_processes', return_value=[dict(pid=11, role='vmm', label='VMM')]), \
                    patch.object(lp, 'sample_footprints', return_value={11: dict(footprint=lp.MIB * 4400, resident=lp.MIB * 400,
                                                                                lifetime_max_footprint=lp.MIB * 4400)}), \
                    patch.object(lp, 'sysctl_int', return_value=8 * 1024 ** 3), \
                    patch.object(lp, 'gpu_identity', return_value={'model': 'Apple M2'}), \
                    patch.object(lp, 'guest_run', guest), patch.object(lp.time, 'sleep'), \
                    redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(lp.cmd_memory(args), 0)
            result = json.loads((session_dir / 'memory.json').read_text())
        self.assertEqual(result['kind'], 'memory')
        self.assertEqual(result['configured'], dict(guest_memory_mib=4096, graphics_memory_mib=2048, cpus=4))
        self.assertEqual(result['limen']['total_footprint_mib'], 4400.0)
        self.assertEqual(result['free_page_reporting']['returned_gib'], 1.0)
        self.assertEqual(result['guest']['components']['game']['pss_mib'], 400.0)
        self.assertTrue(any('available' in p for p in result['problems']))
        self.assertIn('Linux: total 3918 MiB', printed.getvalue())

    def test_without_session_or_ssh(self):
        snapshot = host_snapshot(0, 6400, 64000, 32000, 0, 0, 0, 0, 1000.0, 50.0)
        args = argparse.Namespace(seconds=0.0, interval=1.0, no_guest=False, label=None, json=None)
        with patch.object(lp, 'optional_session', return_value=(None, 'No running Limen VMM.')), \
                patch.object(lp, 'host_memory_snapshot', return_value=snapshot), \
                patch.object(lp, 'sysctl_int', return_value=None), patch.object(lp, 'gpu_identity', return_value={}), \
                redirect_stdout(io.StringIO()) as printed:
            self.assertEqual(lp.cmd_memory(args), 0)
        self.assertIn('Host figures only', printed.getvalue())

        class NoSsh:
            ssh_port, app_state = None, Path('/nonexistent')
        with self.assertRaises(lp.GuestUnavailable):
            lp.guest_run(NoSsh(), ['sh', '-s'], '')


def memory_result(**configured):
    base = dict(guest_memory_mib=4096, graphics_memory_mib=2048, cpus=4)
    base.update(configured)
    host = dict(seconds=60.0, memsize_gib=8.0, swap_used_mib=dict(start=1000.0, end=2000.0, delta=1000.0),
                rates=dict(swapins_per_s=10.0, swapouts_per_s=20.0, decompressions_per_s=3000.0, compressions_per_s=1.0),
                compressor_mib=dict(end=900.0), free_mib=dict(min=60.0), disk_free_gib=dict(min=5.0),
                gpu_memory=dict(in_use_mib=700.0))
    identity = dict(host={'model': 'Mac14,2'}, guest_app='steam_app_11020', display_size='1280x720',
                    game_worker_driver=['/a/libvulkan_kosmickrisp.dylib'], stack={'Selected stack': 'x'},
                    runtime='r', app_bundle='/A.app', game_worker_env={})
    return dict(kind='memory', host=host, identity=identity, configured=base,
                limen=dict(total_footprint_mib=5000.0, by_role=dict(vmm=dict(footprint_mib=4400.0))),
                guest=dict(meminfo_mib=dict(available=300), components={'game': dict(pss_mib=400.0)}),
                free_page_reporting=dict(returned_gib=1.5))


class MemoryCompare(unittest.TestCase):
    def test_rules(self):
        self.assertEqual(lp.memory_compare_rules(memory_result(), memory_result()), ([], []))
        refusals, _ = lp.memory_compare_rules(memory_result(), memory_result(guest_memory_mib=3072))
        self.assertEqual(len(refusals), 1)
        self.assertIn('guest_memory differs: 4096 vs 3072', refusals[0])
        refusals, warnings = lp.memory_compare_rules(memory_result(), memory_result(graphics_memory_mib=1024),
                                                     allow={'graphics_memory'})
        self.assertEqual(refusals, [])
        self.assertIn('graphics_memory differs', warnings[0])
        hostless = dict(memory_result(), identity=None)
        refusals, _ = lp.memory_compare_rules(memory_result(), hostless)
        self.assertIn('host figures only', refusals[0])
        other_driver = memory_result()
        other_driver['identity'] = dict(other_driver['identity'], game_worker_driver=['/b/libvulkan_kosmickrisp.dylib'])
        refusals, _ = lp.memory_compare_rules(memory_result(), other_driver)
        self.assertIn('driver differs', refusals[0])

    def test_rows_and_command(self):
        rows = lp.memory_rows(memory_result())
        self.assertEqual((rows['swap growth MiB'], rows['vmm footprint MiB'], rows['Linux game MiB'],
                          rows['free-page returned GiB']), (1000.0, 4400.0, 400.0, 1.5))
        with tempfile.TemporaryDirectory() as raw:
            a, b, s = Path(raw) / 'a.json', Path(raw) / 'b.json', Path(raw) / 's.json'
            a.write_text(json.dumps(memory_result()))
            b.write_text(json.dumps(memory_result(guest_memory_mib=3072)))
            s.write_text(json.dumps(sample()))
            args = argparse.Namespace(a=str(a), b=str(b), allow=None, force=False)
            with redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(lp.cmd_compare(args), 2)
            self.assertIn('REFUSED: guest_memory differs', printed.getvalue())
            args.allow = ['guest_memory']
            with redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(lp.cmd_compare(args), 0)
            self.assertIn('swapins/s', printed.getvalue())
            with self.assertRaises(SystemExit):
                lp.cmd_compare(argparse.Namespace(a=str(a), b=str(s), allow=None, force=False))


# ---------------------------------------------------------------- frame

def image(width, height, black=(), fill=(90, 120, 30)):
    """r, g, b planes of a solid image with the given black pixels."""
    n = width * height
    r, g, b = bytearray([fill[0]] * n), bytearray([fill[1]] * n), bytearray([fill[2]] * n)
    for x, y in black:
        i = y * width + x
        r[i] = g[i] = b[i] = 0
    return width, height, bytes(r), bytes(g), bytes(b)


def filtered_png(width, height, rgb, filters):
    """A PNG whose rows use the given filter types (to test the reader's unfiltering)."""
    stride, raw, previous = width * 3, bytearray(), bytearray(width * 3)
    for y in range(height):
        line = rgb[y * stride:(y + 1) * stride]
        kind = filters[y % len(filters)]
        out = bytearray(stride)
        for i in range(stride):
            a = line[i - 3] if i >= 3 else 0
            b, c = previous[i], previous[i - 3] if i >= 3 else 0
            if kind == 0:
                predictor = 0
            elif kind == 1:
                predictor = a
            elif kind == 2:
                predictor = b
            elif kind == 3:
                predictor = (a + b) >> 1
            else:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                predictor = a if pa <= pb and pa <= pc else b if pb <= pc else c
            out[i] = (line[i] - predictor) & 0xff
        raw += bytes([kind]) + out
        previous = bytearray(line)
    return (b'\x89PNG\r\n\x1a\n' + lp.png_chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0))
            + lp.png_chunk(b'IDAT', zlib.compress(bytes(raw))) + lp.png_chunk(b'IEND', b''))


class FrameAnalysis(unittest.TestCase):
    def test_isolated_black_pixels(self):
        # (5,5) isolated; (10,10)+(11,10) a pair (not isolated); (0,3) on the border (not counted).
        stats = lp.frame_stats(*image(20, 16, black=[(5, 5), (10, 10), (11, 10), (0, 3)]))
        self.assertEqual((stats['black'], stats['isolated_black'], stats['isolated_examples']), (4, 1, [[5, 5]]))
        self.assertFalse(stats['fully_black'] or stats['uniform'])
        self.assertEqual(stats['dominant_color'], [90, 120, 30])
        self.assertTrue(any('isolated exact-black' in f for f in stats['findings']))  # 1 of 320 pixels

    def test_black_and_uniform_frames(self):
        black = lp.frame_stats(*image(8, 8, fill=(0, 0, 0)))
        self.assertTrue(black['fully_black'] and black['uniform'])
        self.assertEqual((black['isolated_black'], black['findings']), (0, ['fully black frame']))
        grey = lp.frame_stats(*image(8, 8, fill=(40, 40, 40)))
        self.assertEqual(grey['findings'], ['uniform frame: every pixel is [40, 40, 40]'])
        self.assertEqual(grey['mean_luma'], 40.0)

    def test_png_roundtrip_and_filters(self):
        width, height, r, g, b = image(7, 6, black=[(3, 3)], fill=(200, 17, 99))
        rgb = lp.interleave(r, g, b)
        for index in range(len(rgb)):  # a gradient so every filter predicts something
            rgb[index] = (rgb[index] + index * 7) & 0xff
        with tempfile.TemporaryDirectory() as raw:
            plain = Path(raw) / 'plain.png'
            lp.write_png(plain, width, height, rgb)
            self.assertEqual(lp.interleave(*lp.read_png(plain)[2:]), rgb)
            filtered = Path(raw) / 'filtered.png'
            filtered.write_bytes(filtered_png(width, height, bytes(rgb), [0, 1, 2, 3, 4]))
            self.assertEqual(lp.interleave(*lp.read_png(filtered)[2:]), rgb)

    def test_diff(self):
        a = image(10, 10)
        same, diff_image = lp.diff_frames(a, image(10, 10))
        self.assertTrue(same['identical'])
        self.assertEqual(diff_image[:3], bytes([30, 40, 10]))  # dimmed frame
        b = image(10, 10, black=[(2, 3)])
        result, diff_image = lp.diff_frames(a, b)
        self.assertEqual((result['differing'], result['max_channel_delta'], result['bounding_box']), (1, 120, [2, 3, 2, 3]))
        self.assertEqual(diff_image[(3 * 10 + 2) * 3:(3 * 10 + 2) * 3 + 3], b'\xff\x00\xff')
        near = image(10, 10, fill=(92, 120, 30))
        self.assertTrue(lp.diff_frames(a, near, tolerance=2)[0]['identical'])
        self.assertEqual(lp.diff_frames(a, near)[0]['differing'], 100)
        mismatch, none = lp.diff_frames(a, image(12, 10))
        self.assertEqual((mismatch['comparable'], none), (False, None))
        self.assertIn('10x10 vs 12x10', mismatch['reason'])

    def test_unpack_bgrx_with_row_padding(self):
        # 2x2 BGRX with 4 padding bytes per row: pixel (1,0) is red, (0,1) is black.
        rows = [bytes([0, 0, 255, 0, 0, 0, 255, 0]), bytes([0, 0, 0, 0, 255, 0, 0, 0])]
        data = b''.join(row + b'PADS' for row in rows)
        header = dict(width=2, height=2, bytes_per_line=12, bits_per_pixel=32,
                      red_mask=0xff0000, green_mask=0xff00, blue_mask=0xff)
        width, height, r, g, b = lp.unpack_pixels(header, data)
        self.assertEqual((r, g, b), (bytes([255, 255, 0, 0]), bytes(4), bytes([0, 0, 0, 255])))
        with self.assertRaises(ValueError):
            lp.unpack_pixels(dict(header, bits_per_pixel=16), data)

    def test_window_choice(self):
        windows = lp.parse_window_tree((FIXTURES / 'xwininfo.txt').read_text())
        self.assertEqual(len(windows), 6)
        self.assertEqual(windows[1], dict(id='0x600010', name='TrackMania Nations Forever', instance='tmforever.exe',
                                          klass='steam_app_11020', width=1280, height=720))
        self.assertEqual(windows[2]['name'], None)
        ids = [w['id'] for w in lp.game_window_candidates(windows, 'steam_app_11020')]
        self.assertEqual(ids, ['0x600010', '0x600030'])  # largest first, 1x1 IME window skipped
        self.assertEqual([w['id'] for w in lp.game_window_candidates(windows)], ['0x600010', '0x600030'])
        self.assertEqual(lp.game_window_candidates(windows, 'steam_app_1'), [])

    def test_frame_command_with_fake_guest(self):
        width, height = 6, 4
        bgrx = bytearray()
        for y in range(height):
            for x in range(width):
                bgrx += b'\0\0\0\0' if (x, y) == (2, 2) else bytes([10, 20, 30, 0])
        header = dict(window='0x600010', width=width, height=height, bytes_per_line=width * 4, bits_per_pixel=32,
                      red_mask=0xff0000, green_mask=0xff00, blue_mask=0xff, time=1.0)
        payload = zlib.compress(bytes(bgrx))

        def record(h, body=b''):
            return json.dumps(dict(h, length=len(body))).encode() + b'\n' + body
        stream = record(header, payload) + record(dict(error='no viewable candidate window'))
        calls = []

        def guest(session, remote, script, timeout=60):
            calls.append(remote)
            self.assertIn(b'XGetImage', script)
            return (FIXTURES / 'xwininfo.txt').read_bytes() if remote[2] == 'list' else stream
        with tempfile.TemporaryDirectory() as raw:
            out = Path(raw) / 'out'
            reference = Path(raw) / 'ref.png'
            ref = image(width, height, fill=(30, 20, 10))
            lp.write_png(reference, width, height, lp.interleave(*ref[2:]))

            class FakeSession:
                warnings, session = [], Path(raw)
                display = [dict(app_name='steam_app_11020')]

                def identity(self):
                    return dict(host={'model': 'Mac14,2'})
            args = argparse.Namespace(from_png=None, window=None, window_class=None, count=2, interval=0.5,
                                      reference=str(reference), tolerance=0, out=str(out), name=None, label='m2',
                                      json=None)
            with patch.object(lp, 'Session', return_value=FakeSession()), patch.object(lp, 'guest_run', guest), \
                    patch.object(lp, 'gpu_identity', return_value={'model': 'Apple M2', 'family': 'AGXAcceleratorG14G'}), \
                    redirect_stdout(io.StringIO()):
                self.assertEqual(lp.cmd_frame(args), 0)
            result = json.loads((out / 'frame.json').read_text())
            self.assertEqual(calls[1][:5], ['python3', '-', 'grab', '2', '0.5'])
            self.assertEqual(calls[1][5:], ['0x600010', '0x600030'])
            first, second = result['frames']
            self.assertEqual((first['window_class'], first['stats']['black'], first['stats']['isolated_black']),
                             ('steam_app_11020', 1, 1))
            self.assertEqual(first['reference']['differing'], 1)
            self.assertTrue((out / 'frame-1.png').is_file() and (out / 'diff-1.png').is_file())
            self.assertEqual(lp.read_png(out / 'frame-1.png')[2][0], 30)  # red channel from BGRX
            self.assertEqual(second['error'], 'no viewable candidate window')
            self.assertEqual(result['gpu']['family'], 'AGXAcceleratorG14G')
            self.assertTrue(any('no viewable' in p for p in result['problems']))
            # Offline analysis of the saved PNG gives the same numbers.
            offline = lp.analyze_frame_file(out / 'frame-1.png')
            self.assertEqual(offline['stats']['isolated_black'], 1)


# ---------------------------------------------------------------- pipelines

class Pipelines(unittest.TestCase):
    def setUp(self):
        self.lines = (FIXTURES / 'pipelines.log').read_text().splitlines()

    def test_summary(self):
        s = lp.summarize_pipelines(self.lines)
        self.assertEqual(s['compiler_lines']['by_path'], {'msc': 1, 'msl': 2, 'msl-cache': 1, 'meta-msl': 1})
        self.assertEqual(s['compiler_lines']['reasons'], {'msl: runtime sampler reduction may require MSL': 2})
        self.assertEqual(s['msl_share'], 0.4)
        self.assertEqual(s['shader_compile_events']['by_worker'], {'4242': {'msc': 1, 'msl': 1}, '4243': {'msl-cache': 1}})
        m = s['msc_worker']
        self.assertEqual((m['requests'], m['request_bytes'], m['failures'], m['fallbacks']), (2, 6368, 1, 1))
        self.assertEqual(m['converters'], {'b81a697dd3e08424b1b1b9d6333c2815ec2bc1ebcba1608df8e84cf2cebdf53b':
                                           'libmetalirconverter.dylib'})
        self.assertEqual(s['future_msl_cache'], {'stored': {'count': 1, 'bytes': 14000}, 'rejected': {'count': 1, 'bytes': 0}})
        self.assertEqual(s['msc_cache'], {'render hit': 1, 'render miss': 1})
        self.assertEqual(s['waited_compiles'], 1)
        self.assertEqual(s['gpl_fallbacks'], {'body-compilation': 1})
        self.assertEqual(s['pipeline_cache'], {'load': 1, 'incompatible-or-invalid-header': 1})
        self.assertEqual(s['metal_cache'][0]['loaded'], '19')
        self.assertEqual(s['metal_cache'][1], dict(event='store', saved='1', bytes='67040', misses='1'))
        t = s['timings']
        self.assertEqual((t['pipeline_future']['count'], t['pipeline_future']['max_ms']), (3, 750.0))
        self.assertEqual((t['host_pipeline_create']['count'], t['host_pipeline_create']['max_ms']), (2, 117.22))
        self.assertEqual(t['msc_conversion']['total_ms'], 42.0)
        self.assertIsNone(t['msc_cache_lookup'])
        game = lp.summarize_pipelines(self.lines, worker=4242)
        self.assertEqual(game['shader_compile_events']['by_path'], {'msc': 1, 'msl': 1})
        self.assertEqual(game['timings']['pipeline_future']['count'], 2)

    def test_decode_cache_entries(self):
        msl = (b'// Generated by Mesa compiler\n#include <metal_stdlib>\nusing namespace metal;\n'
               b'[[clang::math_mode(safe)]] float a;\n[[clang::math_mode(relaxed)]] float b;\n'
               b'vertex VertexOut main0(uint v [[vertex_id]]) {}\nfragment float4 main1() {}\n')
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw) / 'cache'
            (root / 'ab').mkdir(parents=True)
            (root / 'plain.bin').write_bytes(b'FMSL\x02\0\0\0' + msl)
            (root / 'ab' / 'zipped').write_bytes(b'\x01\x02header' + zlib.compress(msl.replace(b'safe', b'relaxed'), 9))
            (root / 'ab' / 'msc').write_bytes(b'hdr' + zlib.compress(b'MSC1\x01\0\0\0' + bytes(64), 9))
            (root / 'junk').write_bytes(b'no stream here')
            (root / 'index').write_bytes(b'\0' * 64)
            before = sorted((p, p.stat().st_mtime) for p in root.rglob('*'))
            out = Path(raw) / 'decoded'
            result = lp.decode_msl_dir(root, out)
            self.assertEqual(sorted((p, p.stat().st_mtime) for p in root.rglob('*')), before)  # read-only
        self.assertEqual(result['kinds'], {'msl': 2, 'msc': 1, 'undecoded': 1})
        self.assertEqual(result['math_mode_pragmas'], {'safe': 1, 'relaxed': 3, 'fast': 0})
        self.assertEqual(result['entries_with_math_mode'], {'safe': 1, 'relaxed': 2, 'fast': 0})
        self.assertEqual(result['stage_functions'], {'vertex': 2, 'fragment': 2})
        self.assertEqual(result['scanned'], 4)

    def test_command_on_log_files(self):
        with tempfile.TemporaryDirectory() as raw:
            cache = Path(raw) / 'metal'
            cache.mkdir()
            (cache / 'a.metalarc').write_bytes(b'x' * 2048)
            target = Path(raw) / 'pipelines.json'
            args = argparse.Namespace(log=[str(FIXTURES / 'pipelines.log')], seconds=None, all_workers=False,
                                      worker=None, cache_dir=[str(cache), str(Path(raw) / 'missing')],
                                      decode_msl=None, decode_out=None, label=None, json=str(target))
            with redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(lp.cmd_pipelines(args), 0)
            result = json.loads(target.read_text())
        self.assertEqual(result['kind'], 'pipelines')
        self.assertEqual(result['caches']['extra-1']['files'], 1)
        self.assertTrue(result['caches']['extra-2']['missing'])
        self.assertTrue(any('converter worker failures' in p for p in result['problems']))
        self.assertIn('KK compile paths', printed.getvalue())


class GuestScripts(unittest.TestCase):
    def test_scripts_parse(self):
        compile(lp.FRAME_SCRIPT, 'frame-helper', 'exec')
        for script in (lp.GUEST_MEMORY_SCRIPT, lp.GUEST_SCRIPT):
            checked = subprocess.run(['/bin/sh', '-n'], input=script, capture_output=True, text=True)
            self.assertEqual(checked.returncode, 0, checked.stderr)


class ReportKinds(unittest.TestCase):
    def test_new_kinds_are_bundled(self):
        frame = dict(kind='frame', label='m2', gpu={'model': 'Apple M2', 'family': 'AGXAcceleratorG14G', 'cores': 8},
                     frames=[dict(index=1, png='/r/frame-1.png', stats=lp.frame_stats(*image(4, 4)),
                                  reference=dict(comparable=True, differing_share=0.25)),
                             dict(index=2, error='no viewable candidate window')],
                     problems=['frame-1.png: fully black frame'])
        memory = memory_result()
        memory['host'].update(pressure=dict(end='warn', worst='critical'),
                              swap_used_mib=dict(start=1000.0, end=2000.0, delta=1000.0),
                              free_mib=dict(end=60.0, min=60.0), compressor_mib=dict(end=900.0),
                              disk_free_gib=dict(end=5.0, min=5.0))
        memory['limen'] = dict(processes=[dict(footprint_mib=4400.0, resident_mib=400.0, window_max_footprint_mib=4500.0,
                                               label='VMM (Linux memory)')], total_footprint_mib=4400.0)
        memory['guest'] = lp.guest_memory_breakdown(lp.parse_guest_memory((FIXTURES / 'guest-memory.txt').read_text()))
        pipelines = dict(kind='pipelines', summary=lp.summarize_pipelines((FIXTURES / 'pipelines.log').read_text().splitlines()),
                         caches={'metal': dict(path='/c', files=3, mib=1.0)})
        with tempfile.TemporaryDirectory() as raw:
            directory = Path(raw)
            for name, data in (('frame.json', frame), ('memory.json', memory), ('pipelines.json', pipelines)):
                (directory / name).write_text(json.dumps(data))
            with redirect_stdout(io.StringIO()):
                self.assertEqual(lp.cmd_report(argparse.Namespace(dir=raw, out=None)), 0)
            text = (directory / 'report.md').read_text()
        for expected in ('## Memory `memory.json`', '| 4400.0 | 400.0 | 4500.0 | VMM (Linux memory) |',
                         '| 400.0 | 100.0 | 1 | game |', '## Frames `frame.json` m2', '| `frame-1.png` | 4x4 | 0 | 0 |',
                         '25.00% differ', 'error: no viewable', '## Shader compilation `pipelines.json`',
                         "'msl': 2", '- cache metal: 3 files, 1.0 MiB', 'frame-1.png: fully black frame',
                         'Free-page reporting returned 1.5 GiB'):
            self.assertIn(expected, text)


# ---------------------------------------------------------------- standalone kit

class StandaloneKit(unittest.TestCase):
    def test_modules_import_only_the_standard_library(self):
        allowed = set(getattr(sys, 'stdlib_module_names', ())) | {'__future__', 'gpu_clients'}
        if len(allowed) < 10:
            self.skipTest('sys.stdlib_module_names needs Python 3.10')
        for name in build_profile_kit.MODULES:
            tree = ast.parse((Path(lp.TOOLS) / name).read_text())
            for node in ast.walk(tree):
                modules = ([a.name for a in node.names] if isinstance(node, ast.Import)
                           else [node.module] if isinstance(node, ast.ImportFrom) else [])
                for module in modules:
                    self.assertIn(module.split('.')[0], allowed, (name, module))

    def test_kit_runs_without_a_checkout(self):
        with tempfile.TemporaryDirectory() as raw:
            archive = build_profile_kit.build(Path(raw) / 'kit.zip')
            with zipfile.ZipFile(archive) as opened:
                names = sorted(opened.namelist())
                self.assertEqual(names, [f'limen-profile-kit/{n}' for n in
                                         ('MANIFEST.txt', 'README.txt', 'gpu_clients.py', 'limen-profile', 'limen_profile.py')])
                self.assertEqual(opened.getinfo('limen-profile-kit/limen-profile').external_attr >> 16 & 0o777, 0o755)
                opened.extractall(raw)
            kit = Path(raw) / 'limen-profile-kit'
            os.chmod(kit / 'limen-profile', 0o755)
            png = Path(raw) / 'black.png'
            lp.write_png(png, 4, 4, bytes(48))
            work = Path(raw) / 'work'
            work.mkdir()
            done = subprocess.run([str(kit / 'limen-profile'), 'frame', '--from-png', str(png), '--json', 'f.json'],
                                  cwd=work, capture_output=True, text=True, timeout=60)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertIn('fully black frame', done.stdout)
            self.assertEqual(json.loads((work / 'f.json').read_text())['frames'][0]['stats']['black'], 16)
            probe = subprocess.run([sys.executable, '-I', '-c',
                                    'import sys; sys.path.insert(0, sys.argv[1]); import limen_profile as l; '
                                    'print(l.IN_CHECKOUT, l.RESULTS_ROOT)', str(kit)],
                                   cwd=work, capture_output=True, text=True, timeout=60)
            self.assertEqual(probe.stdout.split()[0], 'False', probe.stderr)
            self.assertTrue(probe.stdout.split()[1].endswith('limen-profile-results'))
            again = build_profile_kit.build(Path(raw) / 'again.zip')
            self.assertEqual(archive.read_bytes(), again.read_bytes())  # reproducible
        self.assertTrue(lp.IN_CHECKOUT)


if __name__ == '__main__':
    unittest.main()
