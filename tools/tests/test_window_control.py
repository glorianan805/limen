"""Exercise the actual bridge against a socket compositor; no VM or guest writes."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader('window_control', str(ROOT / 'guest/runtime/limen-window-control'))
CONTROL = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(CONTROL)


class Compositor:
    """Two identically titled windows. The first deliberately ignores close."""
    def __init__(self, directory, metadata=False):
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(str(Path(directory) / 'wayland-test'))
        self.server.listen(1)
        self.requests = []
        self.alive = {0xff000001, 0xff000002}
        self.active = 0xff000001
        self.minimized = set()
        self.metadata_enabled = metadata
        self.metadata = {}
        self.metadata_manager = None
        self.stall_next_sync = False
        self.thread = threading.Thread(target=self.run)
        self.thread.start()

    @staticmethod
    def string(text):
        data = text.encode() + b'\0'
        return struct.pack('=I', len(data)) + data + b'\0' * (-len(data) % 4)

    def event(self, obj, opcode, data=b''):
        self.client.sendall(struct.pack('=II', obj, ((len(data) + 8) << 16) | opcode) + data)

    def exact(self, size):
        data = b''
        while len(data) < size:
            chunk = self.client.recv(size - len(data))
            if not chunk:
                raise EOFError()
            data += chunk
        return data

    def run(self):
        self.client = self.server.accept()[0]
        try:
            while True:
                obj, word = struct.unpack('=II', self.exact(8))
                opcode = word & 65535
                body = self.exact((word >> 16) - 8)
                self.requests.append((obj, opcode, body))
                if obj == 1 and opcode == 1:
                    registry, = struct.unpack('=I', body)
                    for name, interface, version in [(10, 'zwlr_foreign_toplevel_manager_v1', 3), (11, 'wl_seat', 8)]:
                        self.event(registry, 0, struct.pack('=I', name) + self.string(interface) + struct.pack('=I', version))
                    if self.metadata_enabled:
                        self.event(registry, 0, struct.pack('=I', 12) + self.string('limen_toplevel_process_manager_v1') + struct.pack('=I', 1))
                elif obj == 2 and opcode == 0:
                    name, = struct.unpack_from('=I', body)
                    handle, = struct.unpack_from('=I', body, len(body) - 4)
                    if name == 12:
                        self.metadata_manager = handle
                    if name == 10:
                        for window in sorted(self.alive):
                            self.event(handle, 0, struct.pack('=I', window))
                            self.event(window, 0, self.string('Same title'))
                            self.event(window, 1, self.string('game.exe'))
                            self.event(window, 4, struct.pack('=II', 4, 2) if window == self.active else struct.pack('=I', 0))
                            self.event(window, 5)
                elif obj == self.metadata_manager and opcode == 0:
                    handle, = struct.unpack('=I', body)
                    pid, xid = self.metadata.get(handle, (0, 0))
                    self.event(obj, 0, struct.pack('=III', handle, pid, xid))
                elif obj == 1 and opcode == 0:
                    callback, = struct.unpack('=I', body)
                    if self.stall_next_sync:
                        # A timeout after a partial header cannot be recovered
                        # by just catching the exception and reading again.
                        self.client.sendall(struct.pack('=I', callback))
                        time.sleep(1)
                        self.client.sendall(struct.pack('=II', 12 << 16, 1))
                        self.stall_next_sync = False
                        continue
                    self.event(callback, 0, struct.pack('=I', 1))
                    self.event(1, 1, struct.pack('=I', callback))
                elif obj in self.alive:
                    if opcode == 4:
                        self.active = obj
                        self.event(obj, 4, struct.pack('=II', 4, 2))
                    elif opcode == 2:
                        self.minimized.add(obj)
                    elif opcode == 3:
                        self.minimized.discard(obj)
                    elif opcode == 5 and obj == 0xff000002:
                        self.alive.remove(obj)
                        self.event(obj, 6)
        except (EOFError, OSError):
            pass
        finally:
            self.client.close()

    def close(self):
        self.thread.join(timeout=2)
        self.server.close()
        assert not self.thread.is_alive()


class AppChooserTests(unittest.TestCase):
    def test_link_chooser_requires_current_identity_and_only_passes_that_identity(self):
        catalogue = unittest.mock.Mock()
        chooser = CONTROL.AppChooser(catalogue)
        identity = 'discovery-' + 'd' * 64
        child = unittest.mock.Mock(returncode=0)
        child.poll.return_value = None
        request = dict(action='link-app', discovery_id=identity, request_id=43)
        with patch.object(CONTROL.os, 'getuid', return_value=1000), \
             patch.object(CONTROL.subprocess, 'Popen', return_value=child) as spawn:
            catalogue.can_link.return_value = False
            with self.assertRaisesRegex(ValueError, 'Restart Limen'):
                chooser.choose(request)
            spawn.assert_not_called()
            catalogue.can_link.return_value = True
            for bad in [None, '../prefix', 'exe-' + 'e' * 64]:
                with self.assertRaises(ValueError):
                    chooser.choose(dict(request, discovery_id=bad))
            chooser.choose(request)
            self.assertEqual(spawn.call_args.args[0],
                [sys.executable, '-I', str(chooser.helper), '--link-app', identity])
            with self.assertRaisesRegex(ValueError, 'reused'):
                chooser.choose(dict(action='add-app', request_id=43))
            chooser.output.write(CONTROL.json.dumps(dict(title_id='exe-' + 'e' * 64, cancelled=False)).encode())
            child.poll.return_value = 0
            chooser.poll()
            self.assertEqual(chooser.result['message'], 'App linked. Refreshing the Library…')
            self.assertFalse(chooser.result['error'])
            catalogue.can_link.return_value = False
            chooser.choose(request)  # The same completed handoff is idempotent.
            self.assertEqual(spawn.call_count, 1)

    def test_chooser_only_runs_the_chooser_and_accepts_a_bounded_identity_reply(self):
        catalogue = unittest.mock.Mock()
        chooser = CONTROL.AppChooser(catalogue)
        child = unittest.mock.Mock(returncode=0)
        child.poll.return_value = None
        with patch.object(CONTROL.os, 'getuid', return_value=1000), \
             patch.object(CONTROL.subprocess, 'Popen', return_value=child) as spawn:
            chooser.choose(dict(request_id=41))
            self.assertEqual(spawn.call_args.args[0],
                             [sys.executable, '-I', str(chooser.helper)])
            chooser.choose(dict(request_id=41))
            self.assertEqual(spawn.call_count, 1)
            with self.assertRaisesRegex(ValueError, 'Finish choosing'):
                chooser.choose(dict(request_id=42))
            title_id = 'exe-' + 'a' * 64
            chooser.output.write(CONTROL.json.dumps(dict(title_id=title_id, cancelled=False)).encode())
            child.poll.return_value = 0
            chooser.poll()
            self.assertEqual(chooser.result['title_id'], title_id)
            self.assertFalse(chooser.result['error'])
            self.assertIsNone(chooser.child)
            catalogue.refresh.assert_called_once()
            chooser.choose(dict(request_id=41))
            self.assertEqual(spawn.call_count, 1)

    def test_cancel_failure_and_malformed_replies_do_not_add_an_app(self):
        for raw, status, error in [
            (b'{"title_id":null,"cancelled":true}', 0, False),
            (b'[]', 0, True), (b'x' * 4097, 0, True),
            (b'{"title_id":"exe-../../bad","cancelled":false}', 0, True),
            (b'', 1, True),
        ]:
            with self.subTest(raw=raw[:40], status=status):
                catalogue = unittest.mock.Mock()
                chooser = CONTROL.AppChooser(catalogue)
                child = unittest.mock.Mock(returncode=status)
                child.poll.return_value = None
                with patch.object(CONTROL.os, 'getuid', return_value=1000), \
                     patch.object(CONTROL.subprocess, 'Popen', return_value=child):
                    chooser.choose(dict(request_id=1))
                    chooser.output.write(raw)
                    child.poll.return_value = status
                    chooser.poll()
                self.assertEqual(chooser.result['error'], error)
                self.assertIsNone(chooser.result['title_id'])
                catalogue.refresh.assert_not_called()

    def test_inventory_and_chooser_survive_a_missing_compositor(self):
        with tempfile.TemporaryDirectory() as directory:
            service = CONTROL.WindowService(home=Path(directory))
            catalogue = unittest.mock.Mock()
            app = dict(title_id='exe-' + 'b' * 64, display_name='App',
                       installation_state='missing', sources=['windows-installer'])
            unresolved = dict(discovery_id='discovery-' + 'c' * 64,
                              display_name='Installed app', sources=['ea'])
            catalogue.snapshot.return_value = dict(ready=True, apps=[app],
                unresolved_apps=[unresolved], unresolved=1, errors=0)
            service.catalogue = catalogue
            service.chooser.catalogue = catalogue
            with patch.object(CONTROL.os, 'getuid', return_value=1000), \
                 patch.object(CONTROL, 'Bridge', side_effect=OSError('missing')), \
                 patch('sys.stderr'):
                report = service.request(dict(action='refresh-library'))
            self.assertTrue(report['error'])
            self.assertTrue(report['app_add_supported'])
            self.assertTrue(report['app_link_supported'])
            self.assertFalse(report['app_launch_supported'])
            self.assertEqual(report['apps'], [app])
            self.assertEqual(report['unresolved_apps'], [unresolved])
            catalogue.refresh.assert_called_once()
            catalogue.poll.assert_called_once()


class RunningSteamGameTests(unittest.TestCase):
    def test_repeat_launch_restores_minimized_game_without_another_uri(self):
        bridge = unittest.mock.Mock()
        bridge.windows = {17: dict(id='epoch:17', app_id='steam_app_2231770',
                                  active=False, minimized=True)}
        launcher = CONTROL.SteamLauncher()
        with patch.object(CONTROL.os, 'getuid', return_value=1000), \
             patch.object(CONTROL.subprocess, 'Popen') as spawn:
            launcher.launch(dict(app_id=2231770, request_id=1), bridge)
        bridge.request.assert_called_once_with(dict(action='activate', id='epoch:17'))
        spawn.assert_not_called()
        self.assertFalse(launcher.result['error'])
        self.assertEqual(launcher.result['app_id'], 2231770)

    def test_running_window_cannot_bypass_launch_validation(self):
        bridge = unittest.mock.Mock()
        bridge.windows = {17: dict(id='epoch:17', app_id='steam_app_2231770')}
        with patch.object(CONTROL.os, 'getuid', return_value=1000):
            for app_id, request_id in [(True, 1), (2231770, 0), (2231770, True)]:
                with self.assertRaises(ValueError):
                    CONTROL.SteamLauncher().launch(dict(app_id=app_id, request_id=request_id), bridge)
        bridge.request.assert_not_called()


class WindowControlTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.compositor = Compositor(self.directory.name, getattr(self, 'metadata_enabled', False))
        with patch.dict(os.environ, XDG_RUNTIME_DIR=self.directory.name, WAYLAND_DISPLAY='wayland-test'):
            self.bridge = CONTROL.Bridge()

    def tearDown(self):
        self.bridge.sock.close()
        self.compositor.close()
        self.directory.cleanup()

    def test_fullscreen_ownership_survives_focus_loss_and_clears_on_minimize_or_close(self):
        service = CONTROL.WindowService(home=Path(self.directory.name) / 'home')
        service.bridge = self.bridge
        handle = 0xff000001
        for states, owned in [([2, 3], True), ([3], True), ([1, 3], False), ([], False)]:
            data = struct.pack('=I', len(states) * 4) + b''.join(struct.pack('=I', s) for s in states)
            self.bridge.dispatch(handle, 4, data)
            self.assertEqual(service.request({'action': 'list'})['display_mode_owned'], owned)
        self.bridge.dispatch(handle, 4, struct.pack('=II', 4, 3))
        self.assertTrue(service.request({'action': 'list'})['display_mode_owned'])
        self.bridge.dispatch(handle, 6, b'')
        self.assertFalse(service.request({'action': 'list'})['display_mode_owned'])

    def test_screen_sized_borderless_game_is_made_fullscreen_once(self):
        handle = 0xff000001
        self.bridge.windows[handle]['app_id'] = 'steam_app_974630'
        self.bridge.windows[0xff000002]['app_id'] = 'steam'
        checked = []
        def fills(xid, title, app_id):
            checked.append(app_id)
            return app_id == 'steam_app_974630'
        with patch.dict(os.environ, DISPLAY=':0'), patch.object(CONTROL, 'game_needs_fullscreen', side_effect=fills):
            self.bridge.request({'action': 'list'})
            self.bridge.request({'action': 'list'})
        self.assertEqual(checked, ['steam_app_974630'])
        self.assertIn((handle, 8, struct.pack('=I', 0)), self.compositor.requests)
        self.assertEqual(sum(1 for r in self.compositor.requests if r[:2] == (handle, 8)), 1)

    def test_windowed_or_unknown_game_window_is_left_alone_after_retries(self):
        handle = 0xff000001
        self.bridge.windows[handle]['app_id'] = 'game.exe'
        self.bridge.windows[0xff000002]['app_id'] = 'steamwebhelper'
        with patch.dict(os.environ, DISPLAY=':0'), patch.object(CONTROL, 'game_needs_fullscreen', return_value=False) as fills:
            for _ in range(8):
                self.bridge.request({'action': 'list'})
        self.assertEqual(fills.call_count, CONTROL.Bridge.FULLSCREEN_ATTEMPTS)
        self.assertFalse(any(r[:2] == (handle, 8) for r in self.compositor.requests))

    def test_game_window_is_rechecked_slowly_and_caught_after_a_late_resize(self):
        handle = 0xff000001
        self.bridge.windows[handle]['app_id'] = 'TmForever.exe'
        self.bridge.windows[0xff000002]['app_id'] = 'steam'
        attempts, recheck = CONTROL.Bridge.FULLSCREEN_ATTEMPTS, CONTROL.Bridge.FULLSCREEN_RECHECK
        with patch.dict(os.environ, DISPLAY=':0'), \
             patch.object(CONTROL, 'game_needs_fullscreen', return_value=False) as fits:
            for _ in range(attempts + 3 * recheck):
                self.bridge.request({'action': 'list'})
        self.assertEqual(fits.call_count, attempts + 3)
        # The game applies its saved 1280x720 resolution later: the next
        # slow recheck makes it fullscreen, exactly once.
        with patch.dict(os.environ, DISPLAY=':0'), \
             patch.object(CONTROL, 'game_needs_fullscreen', return_value=True) as grows:
            for _ in range(3 * recheck):
                self.bridge.request({'action': 'list'})
        self.assertEqual(grows.call_count, 1)
        self.assertEqual(sum(1 for r in self.compositor.requests if r[:2] == (handle, 8)), 1)

    def test_maximized_or_once_fullscreen_game_window_is_never_forced(self):
        handle = 0xff000001
        self.bridge.windows[handle]['app_id'] = 'steam_app_418370'
        self.bridge.windows[0xff000002]['app_id'] = 'game.exe'
        self.bridge.dispatch(handle, 4, struct.pack('=II', 4, 0))        # maximized
        self.bridge.dispatch(0xff000002, 4, struct.pack('=II', 4, 3))    # fullscreen
        with patch.dict(os.environ, DISPLAY=':0'), \
             patch.object(CONTROL, 'game_needs_fullscreen', return_value=True) as checks:
            self.bridge.request({'action': 'list'})
            # The player leaves fullscreen and unmaximizes: the windowed
            # choice stays; only the never-fullscreen window is checked.
            self.bridge.dispatch(0xff000002, 4, struct.pack('=I', 0))
            self.bridge.dispatch(handle, 4, struct.pack('=I', 0))
            self.bridge.request({'action': 'list'})
        self.bridge.roundtrip()
        self.assertEqual(checks.call_count, 1)
        self.assertEqual([r[0] for r in self.compositor.requests if r[1] == 8], [handle])

    def test_no_display_or_old_compositor_skips_fullscreen_checks(self):
        with patch.object(CONTROL, 'game_needs_fullscreen') as fills:
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop('DISPLAY', None)
                self.bridge.request({'action': 'list'})
            self.bridge.manager_version = 1
            with patch.dict(os.environ, DISPLAY=':0'):
                self.bridge.request({'action': 'list'})
        fills.assert_not_called()

    def test_fullscreen_beyond_ui_list_still_owns_the_display(self):
        service = CONTROL.WindowService(home=Path(self.directory.name) / 'home')
        service.bridge = self.bridge
        for handle in range(129):
            self.bridge.windows[handle] = dict(id=str(handle), title='', app_id='',
                active=False, fullscreen=handle == 128, minimized=False, can_terminate=False)
        report = service.request({'action': 'list'})
        self.assertEqual(len(report['windows']), 128)
        self.assertTrue(report['display_mode_owned'])

    def test_switch_away_and_show_desktop_when_close_is_ignored(self):
        windows = self.bridge.request({'action': 'list'})['windows']
        self.assertEqual(len(windows), 2)
        self.assertNotEqual(windows[0]['id'], windows[1]['id'])
        with patch.object(CONTROL, 'resolve_pid', return_value=None):
            self.bridge.request({'action': 'close', 'id': windows[0]['id']})
        self.assertEqual(len(self.bridge.windows), 2)
        self.bridge.request({'action': 'activate', 'id': windows[1]['id']})
        self.assertEqual(self.compositor.active, 0xff000002)
        self.bridge.request({'action': 'show-desktop'})
        self.assertEqual(self.compositor.minimized, {0xff000001, 0xff000002})
        with self.assertRaisesRegex(ValueError, 'five seconds'):
            self.bridge.request({'action': 'terminate', 'id': windows[0]['id']})

    def test_overview_requires_explicitly_installed_capture_lane(self):
        with patch.object(CONTROL.Path, 'is_file', return_value=False), \
                patch.object(CONTROL.subprocess, 'Popen') as spawn:
            with self.assertRaisesRegex(ValueError, 'previews aren’t available'):
                self.bridge.request({'action': 'overview'})
            spawn.assert_not_called()

    def test_partial_wayland_timeout_reports_error_and_reconnects_with_new_ids(self):
        service = CONTROL.WindowService(home=Path(self.directory.name) / 'home')
        service.bridge = self.bridge
        old = service.request({'action': 'list'})['windows'][0]['id']
        self.compositor.stall_next_sync = True
        with patch('sys.stderr') as log:
            response = service.request({'action': 'activate', 'id': old})
        self.assertTrue(response['error'])
        self.assertIn('Refresh to reconnect', response['message'])
        self.assertIsNone(service.bridge)
        self.assertTrue(log.write.called)
        # A replacement compositor deliberately reuses every protocol handle.
        with tempfile.TemporaryDirectory() as directory:
            replacement = Compositor(directory)
            try:
                with patch.dict(os.environ, XDG_RUNTIME_DIR=directory, WAYLAND_DISPLAY='wayland-test'):
                    new = service.request({'action': 'list'})['windows'][0]['id']
                self.assertNotEqual(old, new)
                with self.assertRaisesRegex(ValueError, 'has closed'):
                    service.request({'action': 'activate', 'id': old})
                service.request({'action': 'show-desktop'})
                self.assertEqual(replacement.minimized, replacement.alive)
                self.assertEqual(service.bridge.closing, {})
            finally:
                if service.bridge is not None:
                    service.bridge.sock.close()
                replacement.close()

    def test_missing_compositor_does_not_disable_future_requests(self):
        service = CONTROL.WindowService(home=Path(self.directory.name) / 'home')
        with tempfile.TemporaryDirectory() as directory, \
             patch.dict(os.environ, XDG_RUNTIME_DIR=directory, WAYLAND_DISPLAY='missing'), \
             patch('sys.stderr'):
            self.assertTrue(service.request({'action': 'list'})['error'])
        service.bridge = self.bridge
        self.assertEqual(len(service.request({'action': 'list'})['windows']), 2)

    def test_server_survives_a_client_read_timeout_and_disconnected_reply(self):
        with tempfile.TemporaryDirectory() as directory:
            compositor = Compositor(directory)
            env = {**os.environ, 'HOME': directory, 'XDG_RUNTIME_DIR': directory, 'WAYLAND_DISPLAY': 'wayland-test'}
            child = subprocess.Popen([sys.executable, LOADER.path], env=env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            try:
                endpoint = str(Path(directory) / 'limen-windows.sock')
                deadline = time.monotonic() + 5
                while not Path(endpoint).exists():
                    self.assertIsNone(child.poll())
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(.01)
                with socket.socket(socket.AF_UNIX) as client:
                    client.connect(endpoint)
                    client.sendall(b'{')
                    # The helper must close this incomplete request on timeout.
                    client.settimeout(3)
                    self.assertEqual(client.recv(1), b'')
                with socket.socket(socket.AF_UNIX) as client:
                    client.connect(endpoint)
                    client.sendall(b'{"action":"list"}\n')
                    client.shutdown(socket.SHUT_RDWR)
                with socket.socket(socket.AF_UNIX) as client:
                    client.settimeout(3)
                    client.connect(endpoint)
                    client.sendall(b'{"action":"list"}\n')
                    import json
                    self.assertEqual(len(json.loads(client.makefile('rb').readline())['windows']), 2)
                self.assertIsNone(child.poll())
            finally:
                child.terminate()
                _, log = child.communicate(timeout=5)
                compositor.close()
            self.assertIn(b'client read failed', log)
            self.assertIn(b'client reply failed', log)

    def test_closed_and_previous_session_handles_are_rejected(self):
        windows = self.bridge.request({'action': 'list'})['windows']
        with patch.object(CONTROL, 'resolve_pid', return_value=None):
            self.bridge.request({'action': 'close', 'id': windows[1]['id']})
        self.assertEqual(len(self.bridge.windows), 1)
        for identifier in (windows[1]['id'], 'old-session:4278190081'):
            with self.assertRaisesRegex(ValueError, 'has closed'):
                self.bridge.request({'action': 'activate', 'id': identifier})

    def test_termination_needs_timeout_and_unchanged_process_identity(self):
        window = self.bridge.request({'action': 'list'})['windows'][0]
        self.bridge.windows[0xff000002]['title'] = 'Different window'
        target = {'pid': 42, 'start': '123', 'xid': '0x100001'}
        with patch.object(CONTROL, 'resolve_pid', return_value=target):
            self.bridge.request({'action': 'close', 'id': window['id']})
            with self.assertRaisesRegex(ValueError, 'five seconds'):
                self.bridge.request({'action': 'terminate', 'id': window['id']})
        handle = next(iter(self.bridge.closing))
        self.bridge.closing[handle] = (CONTROL.time.monotonic() - 6, target)
        with patch.object(CONTROL, 'resolve_pid', return_value={**target, 'start': '456'}):
            with self.assertRaisesRegex(ValueError, 'app changed'):
                self.bridge.request({'action': 'terminate', 'id': window['id']})

    def test_xlib_timeout_cannot_block_compositor_management(self):
        with patch.object(CONTROL.subprocess, 'run', side_effect=CONTROL.subprocess.TimeoutExpired('XRes', 1)):
            self.assertIsNone(CONTROL.resolve_pid('title', 'app'))
        self.assertEqual(len(self.bridge.request({'action': 'list'})['windows']), 2)

    def test_duplicate_foreign_titles_do_not_offer_a_process_signal(self):
        window = self.bridge.request({'action': 'list'})['windows'][0]
        with patch.object(CONTROL, 'resolve_pid') as resolver:
            self.bridge.request({'action': 'close', 'id': window['id']})
            resolver.assert_not_called()
        report = self.bridge.request({'action': 'list'})
        self.assertFalse(any(w['can_terminate'] for w in report['windows']))

    def test_confirmed_termination_signals_only_the_pinned_process(self):
        window = self.bridge.request({'action': 'list'})['windows'][0]
        self.bridge.windows[0xff000002]['title'] = 'Different window'
        target = {'pid': 42, 'start': '123', 'xid': '0x100001'}
        with patch.object(CONTROL, 'resolve_pid', return_value=target):
            self.bridge.request({'action': 'close', 'id': window['id']})
            handle = next(iter(self.bridge.closing))
            self.bridge.closing[handle] = (CONTROL.time.monotonic() - 6, target)
            fields = ['S'] + ['0'] * 18 + ['123']
            with patch.object(CONTROL.os, 'pidfd_open', return_value=91, create=True) as opened, \
                 patch.object(CONTROL.signal, 'pidfd_send_signal', create=True) as sent, \
                 patch.object(CONTROL.os, 'close') as closed, \
                 patch.object(CONTROL.Path, 'read_text', return_value='42 (game) ' + ' '.join(fields)):
                self.bridge.request({'action': 'terminate', 'id': window['id']})
                opened.assert_called_once_with(42)
                sent.assert_called_once_with(91, CONTROL.signal.SIGKILL)
                closed.assert_called_once_with(91)

    def test_borderless_fullscreen_intent_from_hints(self):
        borderless, decorated = [2, 0, 0, 0, 0], [2, 0, 1, 0, 0]
        fixed = lambda w, h: [48, 0, 0, w, h, w, h, w, h]
        screen = (1280, 720)
        cases = [
            (fixed(1280, 720), borderless, (1280, 720), True),     # borderless fullscreen (SotTR)
            (None, borderless, (1280, 720), True),                 # resizable, screen-sized
            (fixed(1920, 1080), borderless, (1920, 1080), True),   # render size above the output
            (fixed(800, 600), borderless, (800, 600), False),      # small borderless window
            (fixed(1280, 720), decorated, (1280, 720), False),     # decorated: needs_fullscreen's case
            (fixed(1280, 720), None, (1280, 720), False),          # no Motif hints
            ([0, 0, 0, 0, 0, 0, 0, 0, 0], borderless, (1920, 1080), False),  # large but resizable
            (fixed(1920, 600), borderless, (1920, 600), False),    # wider, not taller
        ]
        for hints, motif, size, expected in cases:
            self.assertEqual(CONTROL.covers_screen(hints, motif, size, screen), expected, (hints, motif, size))

    def test_game_window_that_cannot_fit_the_work_area_needs_fullscreen(self):
        borderless, decorated, wine = [2, 0, 0, 0, 0], [2, 0, 1, 0, 0], [3, 0x24, 0x3a, 0, 0]
        fixed = lambda w, h: [48, 0, 0, w, h, w, h, w, h]
        resizable = [0] * 9
        screen, workarea = (1280, 720), [0, 24, 1280, 658]  # 24 px bar, 38 px dock
        cases = [
            # Decorated game windows (labwc adds a 27-row titlebar inside the work area).
            (fixed(1280, 720), decorated, (1280, 720), False, True),   # TrackMania windowed 1280x720
            (resizable, wine, (1280, 720), False, True),               # Wine WS_OVERLAPPEDWINDOW
            (None, None, (1280, 720), False, True),                    # no Motif hints: decorated
            (fixed(1024, 768), decorated, (1024, 768), False, True),   # taller than the screen
            (fixed(1280, 640), decorated, (1280, 640), False, True),   # fits the screen, not the work area
            (fixed(1920, 1080), decorated, (1920, 1080), False, True),  # above the output size
            (fixed(1280, 631), decorated, (1280, 631), False, False),  # largest that fits: keeps its titlebar
            (fixed(800, 600), decorated, (800, 600), False, False),    # ordinary windowed play
            (fixed(1280, 720), decorated, (1280, 720), True, False),   # a dialog (WM_TRANSIENT_FOR)
            # Undecorated windows: the borderless rule plus the same fit test.
            (fixed(1280, 720), borderless, (1280, 720), False, True),
            (resizable, borderless, (1280, 700), False, True),         # under the bar, rows behind the dock
            (resizable, borderless, (1920, 1080), False, True),        # large resizable borderless
            (fixed(1280, 658), borderless, (1280, 658), False, False),  # exactly the work area
            (fixed(800, 600), borderless, (800, 600), False, False),   # splash or launcher
            (fixed(1280, 720), borderless, (1280, 720), True, False),  # transient popup
        ]
        for hints, motif, size, transient, expected in cases:
            self.assertEqual(CONTROL.needs_fullscreen(hints, motif, size, screen, workarea, transient),
                             expected, (hints, motif, size, transient))
        # Without _NET_WORKAREA the screen is the limit; decorations still count.
        self.assertTrue(CONTROL.needs_fullscreen(None, decorated, (1280, 700), screen))
        self.assertFalse(CONTROL.needs_fullscreen(None, decorated, (1280, 690), screen))
        # A larger guest output (the Mac window grew) lets the same window fit.
        self.assertFalse(CONTROL.needs_fullscreen(None, decorated, (1280, 720), (1920, 1080),
                                                  [0, 24, 1920, 1018]))

    def test_game_windows_are_proton_and_wine_programs_only(self):
        for app_id in ('steam_app_480', 'steam_proton', 'TmForever.exe', 'heaven.EXE'):
            self.assertTrue(CONTROL.is_game_window(app_id), app_id)
        for app_id in ('steam', 'steamwebhelper', 'steam_protontricks', 'chromium', 'sfwbar', ''):
            self.assertFalse(CONTROL.is_game_window(app_id), app_id)

    def test_x11_class_matching_preserves_dots_in_wine_names(self):
        listing = [(0x05200001, 'Warframe', ('warframe.x64.exe', 'Warframe.x64.exe'))]
        fields = ['S'] + ['0'] * 18 + ['123']
        with patch.object(CONTROL, 'x11_windows', return_value=listing), \
             patch.object(CONTROL, 'xres_pid', return_value=42) as xres, \
             patch.object(CONTROL.Path, 'stat', return_value=type('Stat', (), {'st_uid': os.getuid()})()), \
             patch.object(CONTROL.Path, 'read_text', return_value='42 (game) ' + ' '.join(fields)):
            result = CONTROL.x11_pid('Warframe', 'Warframe.x64.exe')
        self.assertEqual(result, {'pid': 42, 'start': '123', 'xid': '0x05200001'})
        xres.assert_called_once_with(0x05200001)

    def test_x11_lookup_refuses_duplicates_and_partial_class_matches(self):
        one = (0x100001, 'Game', ('game', 'Game'))
        for listing in ([one, (0x200001, 'Game', ('game', 'Game'))],
                        [(0x100001, 'Game', ('other', 'prefix.Game'))]):
            with patch.object(CONTROL, 'x11_windows', return_value=listing), \
                 patch.object(CONTROL, 'xres_pid') as xres:
                self.assertIsNone(CONTROL.x11_pid('Game', 'Game'))
                xres.assert_not_called()


class WindowControlMetadataTests(unittest.TestCase):
    metadata_enabled = True
    setUp = WindowControlTests.setUp
    tearDown = WindowControlTests.tearDown

    def ignored_window(self):
        return self.bridge.request({'action': 'list'})['windows'][0]

    def expire(self):
        started, target = self.bridge.closing[0xff000001]
        self.bridge.closing[0xff000001] = (started - 6, target)

    def test_native_wayland_duplicate_titles_use_socket_peer_and_pidfd(self):
        window = self.ignored_window()
        self.compositor.metadata[0xff000001] = (42, 0)
        fields = ['S'] + ['0'] * 18 + ['123']
        with patch.object(CONTROL.Path, 'stat', return_value=type('Stat', (), {'st_uid': os.getuid()})()), \
             patch.object(CONTROL.Path, 'read_text', return_value='42 (native) ' + ' '.join(fields)), \
             patch.object(CONTROL, 'resolve_pid') as legacy, \
             patch.object(CONTROL.os, 'pidfd_open', return_value=91, create=True) as opened, \
             patch.object(CONTROL.signal, 'pidfd_send_signal', create=True) as sent, \
             patch.object(CONTROL.os, 'close'):
            self.bridge.request({'action': 'close', 'id': window['id']})
            self.expire()
            self.assertTrue(self.bridge.request({'action': 'list'})['windows'][0]['can_terminate'])
            self.bridge.request({'action': 'terminate', 'id': window['id']})
            opened.assert_called_once_with(42)
            sent.assert_called_once_with(91, CONTROL.signal.SIGKILL)
            legacy.assert_not_called()

    def test_ambiguous_x11_uses_exact_compositor_xid(self):
        window = self.ignored_window()
        self.compositor.metadata[0xff000001] = (0, 0x100001)
        self.compositor.metadata[0xff000002] = (0, 0x200001)
        target = {'pid': 42, 'start': '123', 'xid': 0x100001}
        with patch.object(CONTROL, 'resolve_xid', return_value=target) as exact, \
             patch.object(CONTROL, 'resolve_pid') as legacy:
            self.bridge.request({'action': 'close', 'id': window['id']})
            exact.assert_called_once_with(0x100001)
            legacy.assert_not_called()
            self.assertEqual(self.bridge.closing[0xff000001][1], target)

    def test_missing_or_unsafe_metadata_refuses_without_title_fallback(self):
        window = self.ignored_window()
        for metadata in [(0, 0), (1, 0), (42, 9), (os.getpid(), 0)]:
            self.compositor.metadata[0xff000001] = metadata
            self.bridge.closing.clear()
            with patch.object(CONTROL, 'resolve_pid') as legacy, \
                 patch.object(CONTROL.os, 'pidfd_open', create=True) as opened:
                self.bridge.request({'action': 'close', 'id': window['id']})
                self.expire()
                self.assertFalse(self.bridge.request({'action': 'list'})['windows'][0]['can_terminate'])
                with self.assertRaisesRegex(ValueError, 'force this window to quit'):
                    self.bridge.request({'action': 'terminate', 'id': window['id']})
                legacy.assert_not_called()
                opened.assert_not_called()

    def test_native_changed_pid_and_disappearing_peer_refuse(self):
        window = self.ignored_window()
        target = {'pid': 42, 'start': '123', 'source': 'wayland-peer'}
        self.compositor.metadata[0xff000001] = (42, 0)
        with patch.object(CONTROL, 'process_identity', return_value=target):
            self.bridge.request({'action': 'close', 'id': window['id']})
        self.expire()
        for metadata in [(43, 0), (0, 0)]:
            self.compositor.metadata[0xff000001] = metadata
            with patch.object(CONTROL, 'process_identity', return_value={**target, 'pid': 43}), \
                 patch.object(CONTROL.os, 'pidfd_open', create=True) as opened:
                with self.assertRaisesRegex(ValueError, 'app changed'):
                    self.bridge.request({'action': 'terminate', 'id': window['id']})
                opened.assert_not_called()

    def test_native_other_user_refuses(self):
        self.compositor.metadata[0xff000001] = (42, 0)
        with patch.object(CONTROL.Path, 'stat', return_value=type('Stat', (), {'st_uid': os.getuid() + 1})()):
            self.assertIsNone(self.bridge.process_target(0xff000001))

    def test_exact_xres_timeout_refuses(self):
        with patch.object(CONTROL.subprocess, 'run', side_effect=CONTROL.subprocess.TimeoutExpired('XRes', 1)):
            self.assertIsNone(CONTROL.resolve_xid(0x100001))

    def test_exact_x11_unresolved_and_changed_processes_never_signal(self):
        window = self.ignored_window()
        self.compositor.metadata[0xff000001] = (0, 0x100001)
        target = {'pid': 42, 'start': '123', 'xid': 0x100001}
        with patch.object(CONTROL, 'resolve_xid', return_value=target):
            self.bridge.request({'action': 'close', 'id': window['id']})
        self.expire()
        for result in [None, {**target, 'pid': 43}, {**target, 'start': '456'}]:
            with patch.object(CONTROL, 'resolve_xid', return_value=result), \
                 patch.object(CONTROL.os, 'pidfd_open', create=True) as opened:
                with self.assertRaisesRegex(ValueError, 'app changed'):
                    self.bridge.request({'action': 'terminate', 'id': window['id']})
                opened.assert_not_called()
        self.bridge.closing.clear()
        with patch.object(CONTROL, 'resolve_xid', return_value=None):
            self.bridge.request({'action': 'close', 'id': window['id']})
        self.assertFalse(self.bridge.request({'action': 'list'})['windows'][0]['can_terminate'])


@unittest.skipUnless(sys.platform == 'linux' and os.environ.get('LIMEN_TEST_LABWC'),
                     'opt-in Linux container smoke; never connects to a user desktop')
class LabwcMetadataIntegrationTests(unittest.TestCase):
    def test_real_compositor_associates_duplicate_native_windows_with_their_peers(self):
        with tempfile.TemporaryDirectory(prefix='limen-window-test-') as directory:
            env = {**os.environ, 'XDG_RUNTIME_DIR': directory,
                   'XDG_CONFIG_HOME': directory, 'XDG_CACHE_HOME': directory,
                   'WLR_BACKENDS': 'headless', 'WLR_RENDERER': 'pixman',
                   'WLR_HEADLESS_OUTPUTS': '1', 'WAYLAND_DISPLAY': 'wayland-0'}
            config = Path(directory) / 'config'
            config.mkdir()
            (config / 'rc.xml').write_text('<labwc_config/>')
            children = []
            bridge = None
            with open(Path(directory) / 'compositor.log', 'w+') as log:
                try:
                    compositor = subprocess.Popen([env['LIMEN_TEST_LABWC'], '-C', str(config)],
                                                  env=env, stdout=log, stderr=log)
                    children.append(compositor)
                    deadline = time.monotonic() + 10
                    while not (Path(directory) / 'wayland-0').exists():
                        if compositor.poll() is not None or time.monotonic() > deadline:
                            log.seek(0)
                            self.fail(log.read())
                        time.sleep(0.05)
                    globals_seen = {}
                    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as registry:
                        registry.settimeout(1)
                        registry.connect(str(Path(directory) / 'wayland-0'))
                        registry.sendall(struct.pack('=III', 1, (12 << 16) | 1, 2))
                        registry.sendall(struct.pack('=III', 1, 12 << 16, 3))

                        def exact(count):
                            data = b''
                            while len(data) < count:
                                chunk = registry.recv(count - len(data))
                                if not chunk:
                                    raise EOFError('Compositor closed registry connection')
                                data += chunk
                            return data

                        while True:
                            obj, word = struct.unpack('=II', exact(8))
                            body = exact((word >> 16) - 8)
                            if obj == 3:
                                break
                            if obj == 2 and word & 65535 == 0:
                                interface, offset = CONTROL.read_string(body, 4)
                                globals_seen[interface] = struct.unpack_from('=I', body, offset)[0]
                    self.assertEqual(globals_seen.get('limen_toplevel_process_manager_v1'), 1)
                    capture = 'ext_foreign_toplevel_image_capture_source_manager_v1'
                    if os.environ.get('LIMEN_TEST_CAPTURE') == '1':
                        self.assertEqual(globals_seen.get(capture), 1)
                    print('Compositor registry:', {key: version for key, version in globals_seen.items()
                                                  if 'toplevel' in key or 'capture' in key}, flush=True)
                    for _ in range(2):
                        children.append(subprocess.Popen(
                            ['foot', '--app-id=limen.test', '--title=Same title', 'sleep', '30'],
                            env=env, stdout=log, stderr=log))
                    with patch.dict(os.environ, env):
                        bridge = CONTROL.Bridge()
                    deadline = time.monotonic() + 10
                    while len(bridge.request({'action': 'list'})['windows']) < 2:
                        if time.monotonic() > deadline:
                            log.seek(0)
                            self.fail(log.read())
                        time.sleep(0.05)
                    self.assertIsNotNone(bridge.process_manager)
                    targets = [bridge.process_target(handle) for handle in bridge.windows]
                    self.assertTrue(all(target is not None for target in targets), targets)
                    self.assertEqual({target['pid'] for target in targets},
                                     {child.pid for child in children[1:]})
                    self.assertEqual({target['source'] for target in targets}, {'wayland-peer'})
                    print('Real labwc duplicate-title native peer mapping:', targets, flush=True)
                finally:
                    if bridge is not None:
                        bridge.sock.close()
                    for child in reversed(children):
                        if child.poll() is None:
                            child.terminate()
                        child.wait(timeout=5)


if __name__ == '__main__':
    unittest.main()
