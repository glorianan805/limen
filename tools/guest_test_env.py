"""Keep guest desktop fixtures from opening XQuartz on a developer's Mac."""
import os
from pathlib import Path
import tempfile

_guard = None


def protect_guest_tests():
    global _guard
    if _guard is None:
        _guard = tempfile.TemporaryDirectory(prefix='limen-guest-x-stubs-')
        directory = Path(_guard.name)
        for name in ('xdpyinfo', 'xprop', 'xwininfo', 'xrandr', 'xset', 'glxinfo',
                     'xdotool', 'wmctrl', 'xev', 'xterm', 'uxterm', 'xmessage'):
            stub = directory / name
            stub.write_text('#!/bin/sh\nexit 1\n')
            stub.chmod(0o755)
        os.environ['PATH'] = str(directory) + os.pathsep + os.environ.get('PATH', '/usr/bin:/bin')
    os.environ.pop('DISPLAY', None)
