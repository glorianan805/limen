"""Offline launch-tree policy controls. No Wine, display or VM is started."""
import json
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

from guest_test_env import protect_guest_tests
protect_guest_tests()

ROOT = Path(__file__).resolve().parents[2]
D = runpy.run_path(str(ROOT / 'guest/runtime/limen-launcher-lifecycle'))
G = runpy.run_path(str(ROOT / 'guest/runtime/limen-game-diagnostics'))


def row(pid, image, own=True, start=1):
    return dict(pid=pid, start=start, image=image, own=own)


GAME = row(42, r'C:\Games\GTAIV.exe')
HELPER = row(43, r'C:\Program Files\Rockstar Games\Social Club\SocialClubHelper.exe')
LAUNCHER = row(44, r'C:\Program Files\Rockstar Games\Launcher\Launcher.exe')


class PolicyTests(unittest.TestCase):
    def test_launcher_only_or_never_observed_main_cannot_trigger_cleanup(self):
        policy = D['CleanupPolicy']()
        for now in (0, 10, 20, 600):
            self.assertEqual(policy.step(now, set(), [HELPER, LAUNCHER]), [])
        # A dead snapshot alone isn't a previously running process.
        self.assertEqual(policy.step(601, {(42, 1)}, [HELPER]), [])

    def test_running_main_then_ten_seconds_close_ten_seconds_kill(self):
        policy = D['CleanupPolicy']()
        self.assertEqual(policy.step(0, {(42, 1)}, [GAME, HELPER, LAUNCHER]), [])
        self.assertEqual(policy.step(100, set(), [HELPER, LAUNCHER]), [])
        self.assertEqual(policy.step(109.99, set(), [HELPER, LAUNCHER]), [])
        self.assertEqual(policy.step(110, set(), [HELPER, LAUNCHER]),
                         [('close', HELPER), ('close', LAUNCHER)])
        self.assertEqual(policy.step(119.99, set(), [HELPER]), [])
        self.assertEqual(policy.step(120, set(), [HELPER]), [('kill', HELPER)])
        self.assertEqual(policy.step(121, set(), [HELPER]), [])

    def test_steam_other_game_other_launch_and_unknown_survivor_restart_grace(self):
        for blocker in (row(50, 'OtherGame.exe'),
                        dict(HELPER, own=False), row(50, 'Launcher.exe'),
                        row(50, 'UnknownHelper.exe')):
            with self.subTest(blocker=blocker):
                policy = D['CleanupPolicy']()
                policy.step(0, {(42, 1)}, [GAME, HELPER])
                policy.step(1, set(), [HELPER])
                self.assertEqual(policy.step(100, set(), [HELPER, blocker]), [])
                self.assertEqual(policy.step(101, set(), [HELPER]), [])
                self.assertEqual(policy.step(110.99, set(), [HELPER]), [])
                self.assertEqual(policy.step(111, set(), [HELPER]), [('close', HELPER)])

    def test_proton_steam_wrapper_is_untouched_and_does_not_deadlock_cleanup(self):
        policy = D['CleanupPolicy']()
        steam = row(50, r'C:\windows\system32\steam.exe')
        policy.step(0, {(42, 1)}, [GAME, HELPER, steam])
        policy.step(1, set(), [HELPER, steam])
        self.assertEqual(policy.step(11, set(), [HELPER, steam]), [('close', HELPER)])
        self.assertEqual(policy.step(21, set(), [HELPER, steam]), [('kill', HELPER)])

    def test_gta_bootstrap_can_close_only_after_presenting_game_exits(self):
        policy = D['CleanupPolicy']()
        bootstrap = row(51, r'S:\steamapps\common\Grand Theft Auto IV\GTAIV\PlayGTAIV.exe')
        keyboard = row(52, r'C:\windows\system32\tabtip.exe')
        self.assertEqual(policy.step(0, set(), [bootstrap, HELPER, keyboard]), [])
        policy.step(1, {(42, 1)}, [GAME, bootstrap, HELPER, keyboard])
        policy.step(2, set(), [bootstrap, HELPER, keyboard])
        self.assertEqual(policy.step(12, set(), [bootstrap, HELPER, keyboard]),
                         [('close', bootstrap), ('close', HELPER)])

    def test_unknown_identity_opt_out_and_restarted_game_prevent_cleanup(self):
        for enabled, uncertain, survivors in ((False, False, [HELPER]),
                (True, True, [HELPER]), (True, False, [HELPER, dict(GAME, start=2)])):
            policy = D['CleanupPolicy'](enabled)
            policy.step(0, {(42, 1)}, [GAME, HELPER])
            policy.step(1, set(), [HELPER])
            self.assertEqual(policy.step(100, set(), survivors, uncertain), [])

    def test_new_helper_after_close_gets_full_grace(self):
        policy = D['CleanupPolicy']()
        policy.step(0, {(42, 1)}, [GAME, HELPER])
        policy.step(1, set(), [HELPER])
        policy.step(11, set(), [HELPER])
        self.assertEqual(policy.step(20, set(), [HELPER, LAUNCHER]), [('close', LAUNCHER)])
        self.assertEqual(policy.step(21, set(), [HELPER, LAUNCHER]), [])
        self.assertEqual(policy.step(30, set(), [HELPER, LAUNCHER]),
                         [('kill', HELPER), ('kill', LAUNCHER)])

    def test_publishers_require_evidence_path_and_exact_executable(self):
        helper = D['publisher_helper']
        self.assertTrue(helper(HELPER['image']))
        self.assertTrue(helper(LAUNCHER['image']))
        self.assertTrue(helper(r'S:\steamapps\common\Grand Theft Auto IV\GTAIV\PlayGTAIV.exe'))
        self.assertFalse(helper(r'C:\OtherGame\PlayGTAIV.exe'))
        self.assertTrue(helper(r'C:\Program Files\Ubisoft\Ubisoft Game Launcher\upc.exe'))
        self.assertTrue(helper(r'C:\Games\BioShock Infinite\2KLauncher\LauncherPatcher.exe'))
        self.assertTrue(helper(r'C:\Program Files\Electronic Arts\EA Desktop\EA Desktop\EADesktop.exe'))
        self.assertTrue(helper(r'C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe'))
        for image in ('Launcher.exe', 'CrGpuMain', 'steam.exe', 'SocialClubHelper.exe',
                      r'C:\Games\Launcher.exe', r'C:\Rockstar Games\GTAIV.exe'):
            self.assertFalse(helper(image), image)

    def test_proc_scope_survives_reparenting_but_not_pid_reuse_or_other_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            env = dict(WINEPREFIX='/prefix/pfx', LIMEN_VN_TELEMETRY_PREFIX='/session/one')
            for item, marker in ((GAME, '/session/one'), (HELPER, '/session/one'),
                                 (dict(LAUNCHER, pid=45), '/session/two')):
                path = proc / str(item['pid'])
                path.mkdir()
                (path / 'stat').write_text(f'{item["pid"]} (name) S 1 ' + '0 ' * 17 + '123')
                (path / 'cmdline').write_bytes(item['image'].encode() + b'\0')
                (path / 'environ').write_bytes(
                    f'WINEPREFIX=/prefix/pfx\0LIMEN_VN_TELEMETRY_PREFIX={marker}\0'.encode())
            rows, unknown = D['process_table'](env, proc)
            self.assertFalse(unknown)
            self.assertEqual(sorted((r['pid'], r['start'], r['own']) for r in rows),
                             [(42, 123, True), (43, 123, True), (45, 123, False)])
            life = D['LauncherLifecycle'](env)
            life.tick(1, {42: 1}, proc)  # presenter belongs to an older PID incarnation
            self.assertFalse(life.policy.seen)

    def test_broker_status_retains_exact_code_and_checks_both_pid_identities(self):
        life = D['LauncherLifecycle']({})
        class Child:
            class Output:
                def fileno(self): return 99
            stdout = Output()
        life.child = Child()
        with patch('os.read', return_value=b'start 42 12 1\nexit 42 12 1 3221225477\n'):
            life.read([GAME])
        self.assertEqual(life.statuses, {(42, 1): -1073741819})
        with patch('os.read', return_value=b'start 42 16 2\nexit 42 16 2 0\n'):
            life.read([GAME])
        self.assertEqual(life.statuses, {(42, 1): -1073741819})

    def test_history_records_only_completed_closures_and_the_final_method(self):
        life = D['LauncherLifecycle']({})
        item = dict(program='SocialClubHelper.exe', pid=43, action='kill')
        life.action_targets[(43, 1)] = item
        with patch.dict(life.tick.__globals__, process_table=lambda *args: ([HELPER], False)):
            self.assertEqual(life.tick(1, {})['launcher_helpers_closed'], [])
        with patch.dict(life.tick.__globals__, process_table=lambda *args: ([], True)):
            self.assertEqual(life.tick(2, {})['launcher_helpers_closed'], [])
        # Wine may retire the broker before it flushes its last helper event.
        # A complete table still confirms this exact incarnation is gone.
        with patch.dict(life.tick.__globals__, process_table=lambda *args: ([], False)):
            self.assertEqual(life.tick(2, {})['launcher_helpers_closed'], [item])
        # PID reuse cannot turn the replacement process into a closure target.
        with patch.dict(life.tick.__globals__, process_table=lambda *args: ([dict(HELPER, start=2)], False)):
            self.assertEqual(life.tick(3, {})['launcher_helpers_closed'], [item])

    def test_finish_preserves_real_game_status_when_killed_helper_returns_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            game = G['GameSessionRecord']({}, 'game.exe', Path(directory))
            game.game_exit_status = 37
            game.record['launcher_helpers_closed'] = [dict(program='Launcher.exe', pid=43, action='kill')]
            game.finish(1, {})
            saved = json.loads(game.path.read_text())
            self.assertEqual(saved['status'], 37)
            self.assertEqual(saved['launcher_helpers_closed'][0]['action'], 'kill')

    def test_broker_cannot_bootstrap_wine_before_real_game_presents(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            game = G['GameSessionRecord']({}, 'PlayGTAIV.exe', root)
            class Broker:
                attempted = False
                starts = 0
                def start(self):
                    self.attempted = True
                    self.starts += 1
                def tick(self, *args): return {}
            broker = game.launcher_lifecycle = Broker()
            proc = root/'proc'
            proc.mkdir()
            game.refresh({}, proc)
            self.assertEqual(broker.starts, 0)
            def snapshot(pid, image):
                p = proc/str(pid)
                p.mkdir()
                (p/'stat').write_text(f'{pid} (name) S ' + '0 '*18 + '1')
                game.path.with_name(f'{game.path.stem}.{pid}.0.present.json').write_text(json.dumps(dict(
                    session_id=game.path.stem, pid=pid, device=0, app_name=image,
                    present_calls=1, completed=False, sequence=1, sample_monotonic_ns=100_000_000_000)))
            snapshot(43, 'SocialClubHelper.exe')
            game.refresh({}, proc)
            self.assertEqual(broker.starts, 0)
            snapshot(42, 'GTAIV.exe')
            game.refresh({}, proc)
            game.refresh({}, proc)
            self.assertEqual(broker.starts, 1)


if __name__ == '__main__':
    unittest.main()
