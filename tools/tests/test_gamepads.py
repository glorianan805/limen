"""Offline evdev contract; no controller, game input or VM is opened."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import copy
import importlib.machinery
import importlib.util
from pathlib import Path
import unittest
import struct
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
loader = importlib.machinery.SourceFileLoader('limen_gamepads', str(ROOT / 'guest/runtime/limen-gamepads'))
spec = importlib.util.spec_from_loader(loader.name, loader)
bridge = importlib.util.module_from_spec(spec)
loader.exec_module(bridge)
NEUTRAL = dict(buttons=0, sticks=[0] * 4, triggers=[0] * 2, hat=[0] * 2)


class FakeDevice:
    def __init__(self, slot):
        self.slot, self.closed, self.states = slot, False, []

    def close(self):
        self.closed = True

    def update(self, pad):
        self.states.append(copy.deepcopy(pad))


class GamepadTests(unittest.TestCase):
    def test_every_button_has_its_standard_linux_code_and_no_extra_press(self):
        for bit, code in enumerate(bridge.BUTTONS):
            pad = dict(NEUTRAL, buttons=1 << bit)
            events = bridge.events(pad)
            self.assertEqual([e for e in events if e[0] == 1 and e[2]], [(1, code, 1)])
            self.assertEqual(events[-1], (0, 0, 0))
        self.assertEqual(bridge.BUTTONS[:4], (0x130, 0x131, 0x134, 0x133))

    def test_both_sticks_triggers_and_hat_have_distinct_axes(self):
        pad = dict(NEUTRAL, sticks=[-32768, 32767, 123, -456], triggers=[65535, 0], hat=[-1, 1])
        self.assertEqual([e for e in bridge.events(pad) if e[0] == 3],
                         [(3, 0, -32768), (3, 1, 32767), (3, 3, 123), (3, 4, -456),
                          (3, 2, 65535), (3, 5, 0), (3, 16, -1), (3, 17, 1)])

    def test_hotplug_multiple_slots_disconnect_and_reconnect(self):
        sink = bridge.Bridge(FakeDevice)
        sink.update([NEUTRAL] * 4)
        original = sink.devices[:]
        sink.update([NEUTRAL, None, NEUTRAL, NEUTRAL])
        self.assertTrue(original[1].closed)
        self.assertIs(sink.devices[2], original[2])
        sink.update([NEUTRAL] * 4)
        self.assertIsNot(sink.devices[1], original[1])
        sink.update([None] * 4)
        self.assertEqual(sink.devices, [None] * 4)

    def test_focus_release_clears_every_held_control_without_unplugging(self):
        sink = bridge.Bridge(FakeDevice)
        sink.update([dict(NEUTRAL, buttons=0x7ff, sticks=[32767] * 4), None, None, None])
        device = sink.devices[0]
        sink.update([NEUTRAL, None, None, None])
        self.assertIs(sink.devices[0], device)
        self.assertEqual(device.states[-1], NEUTRAL)

    def test_malformed_snapshot_cannot_partially_apply(self):
        for invalid in ([NEUTRAL] * 5, [dict(NEUTRAL, buttons=0x8000)] + [None] * 3,
                        [dict(NEUTRAL, sticks=[32768] * 4)] + [None] * 3,
                        [dict(NEUTRAL, triggers=[-1, 0])] + [None] * 3,
                        [dict(NEUTRAL, hat=[2, 0])] + [None] * 3,
                        [dict(NEUTRAL, extra=1)] + [None] * 3,
                        [dict(NEUTRAL, buttons=True)] + [None] * 3):
            sink = bridge.Bridge(FakeDevice)
            with self.assertRaises(ValueError):
                sink.update(invalid)
            self.assertEqual(sink.devices, [None] * 4)

    def test_input_timeout_removes_all_devices(self):
        sink = bridge.Bridge(FakeDevice)
        sink.update([NEUTRAL] * 4)
        devices = sink.devices[:]
        sink.expire(sink.last + 0.99)
        self.assertFalse(any(d.closed for d in devices))
        sink.expire(sink.last + 1)
        self.assertTrue(all(d.closed for d in devices))

    def test_device_failure_releases_other_pads(self):
        sink = bridge.Bridge(FakeDevice)
        sink.update([NEUTRAL] * 4)
        devices = sink.devices[:]
        with patch.object(devices[2], 'update', side_effect=OSError('disconnected')):
            with self.assertRaises(OSError):
                sink.update([NEUTRAL] * 4)
        self.assertTrue(all(d.closed for d in devices))

    def test_kernel_and_guest_recipe_deliver_the_bridge(self):
        source = (ROOT / 'tools/linux-kernel-builder/build.sh').read_text()
        self.assertIn('$config --enable INPUT_UINPUT', source)
        recipe = (ROOT / 'scripts/build-runtime-guest').read_text()
        self.assertEqual(recipe.count('"$project_dir/guest/runtime/limen-gamepads"'), 2)
        self.assertIn('limen-gamepads', (ROOT / 'guest/runtime/limen-agent-service').read_text())

    def test_actual_uinput_setup_uses_modern_abi_and_complete_event_batches(self):
        calls = []
        def ioctl(fd, request, arg=None, mutate=False):
            calls.append((request, arg))
            if request == 0x8100552c:
                arg[:8] = b'input42\0'
        def write(fd, data):
            self.assertEqual(fd, 42)
            self.assertEqual(len(data), 20 * 24)
            self.assertEqual(struct.unpack('=qqHHi', data[-24:]), (0, 0, 0, 0, 0))
            return len(data)
        with patch.object(bridge.os, 'open', return_value=42), \
             patch.object(bridge.os, 'close') as close, \
             patch.object(bridge.fcntl, 'ioctl', side_effect=ioctl), \
             patch.object(bridge.glob, 'glob', return_value=[]), \
             patch.object(bridge.os, 'write', side_effect=write):
            device = bridge.Device(2)
            device.update(NEUTRAL)
            device.close()
            close.assert_called_once_with(42)
        setup = next(value for code, value in calls if code == 0x405c5503)
        self.assertEqual(len(setup), 92)
        self.assertEqual(struct.unpack('=4H80sI', setup)[4].rstrip(b'\0'), b'Limen Controller 3')
        axes = [struct.unpack('=H2x6i', value) for code, value in calls if code == 0x401c5504]
        self.assertEqual(len(axes), 8)
        self.assertEqual(next(a[2:4] for a in axes if a[0] == 0), (-32768, 32767))
        self.assertEqual(next(a[2:4] for a in axes if a[0] == 2), (0, 65535))
        self.assertEqual(next(a[2:4] for a in axes if a[0] == 16), (-1, 1))


if __name__ == '__main__':
    unittest.main()
