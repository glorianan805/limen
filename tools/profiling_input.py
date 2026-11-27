"""Profiling controls through the existing host input path, window-only capture."""
from __future__ import annotations
import ctypes
import json
from pathlib import Path
import subprocess
import time
from validation_interaction import MacOSInteractionBackend, KEY_CODES


class NoWindowCapture:
    """Explicit nonvisual diagnostic; never manufactures a capture or input."""

    allow_capture_focus = False

    def __init__(self, directory: Path):
        self.directory = directory
        directory.mkdir(parents=True, exist_ok=True)

    def capture(self, name: str) -> None:
        with (self.directory / 'skipped-window-captures.jsonl').open('a') as stream:
            stream.write(json.dumps(dict(name=name, captured=False,
                                         reason='explicit background nonvisual diagnostic')) + '\n')


def owned_window_at_bounds(windows: list[dict], pid: int, bounds: list[int]) -> int:
    """Match the exact AX Home window when CG hides its title for privacy."""
    matches = [window['id'] for window in windows
               if window['pid'] == pid and window['layer'] == 0
               and window['bounds'] == bounds]
    if len(matches) != 1:
        raise RuntimeError('no unique owned CG window at the AX Limen bounds')
    return matches[0]


def backend(pid: int, directory: Path, *, capture_only: bool = False,
            host_log: Path | None = None) -> MacOSInteractionBackend:
    directory.mkdir(parents=True, exist_ok=True)
    if capture_only:
        if host_log is None:
            raise ValueError('background capture requires the VMM window identity log')
        # Background windows receive no input, so their trace may never contain
        # an input target ID. Resolve one unambiguous owned content window
        # without AX, activation, or a foreground requirement.
        if 'target_window=' not in host_log.read_text():
            query = '''import CoreGraphics
import Foundation
var ids: [Int] = []
for w in CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String:Any]] {
 if w[kCGWindowOwnerPID as String] as? Int == %d,
    w[kCGWindowLayer as String] as? Int == 0,
    let b = w[kCGWindowBounds as String] as? [String: Double],
    b["Width", default: 0] >= 64, b["Height", default: 0] >= 64 {
  ids.append(w[kCGWindowNumber as String] as! Int)
 }
}
print(String(data: try! JSONSerialization.data(withJSONObject: ids), encoding: .utf8)!)
''' % pid
            ids = json.loads(subprocess.check_output(['swift', '-e', query], text=True))
            if len(ids) != 1:
                raise RuntimeError('background capture needs exactly one owned content window')
            identity = directory / 'window.txt'
            identity.write_text('target_window=' + str(ids[0]) + '\n')
            host_log = identity
        # The VMM logs its own NSWindow ID. Capture-only diagnostics need no
        # AX lookup, no application activation, and no synthetic-input access.
        result = MacOSInteractionBackend(pid, directory, host_log, capture_only=True)
        result.allow_capture_focus = False
        return result
    query = '''import CoreGraphics
for w in CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String:Any]] {
 if w[kCGWindowOwnerPID as String] as? Int == %d,
    let name = w[kCGWindowName as String] as? String,
    (name == "Limen" || name.hasPrefix("Limen – ")) {
  print(w[kCGWindowNumber as String]!); break
 }
}''' % pid
    window = subprocess.check_output(["swift", "-e", query], text=True).strip()
    if not window.isdecimal():
        # CG hides other processes' titles without screen-recording access.
        # AX can still identify Home by title. Never guess the largest window
        # or capture an arbitrary window from this app (Settings can be open).
        result = subprocess.check_output(['osascript', '-e', f'''
tell application "System Events"
tell first process whose unix id is {pid}
set home to first window whose name is "Limen" or name starts with "Limen – "
return (position of home) & (size of home)
end tell
end tell'''], text=True).strip()
        bounds = [int(value.strip()) for value in result.split(',')]
        if len(bounds) != 4:
            raise RuntimeError('AX Limen window has no usable bounds')
        query = '''import CoreGraphics
import Foundation
var owned: [[String: Any]] = []
for w in CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as! [[String:Any]] {
 if w[kCGWindowOwnerPID as String] as? Int == %d,
    let b = w[kCGWindowBounds as String] as? [String: Double] {
  owned.append(["pid": %d, "id": w[kCGWindowNumber as String]!,
    "layer": w[kCGWindowLayer as String]!,
    "bounds": [b["X"]!, b["Y"]!, b["Width"]!, b["Height"]!].map { Int($0.rounded()) }])
 }
}
print(String(data: try! JSONSerialization.data(withJSONObject: owned), encoding: .utf8)!)
''' % (pid, pid)
        windows = json.loads(subprocess.check_output(['swift', '-e', query], text=True))
        window = str(owned_window_at_bounds(windows, pid, bounds))
        (directory / 'window-resolution.json').write_text(json.dumps({
            'method': 'exact owned CG bounds of AX window named Limen',
            'pid': pid, 'window': int(window), 'bounds': bounds,
        }, indent=2) + '\n')
    identity = directory / "window.txt"
    identity.write_text("target_window=" + window + "\n")
    return MacOSInteractionBackend(pid, directory, identity, capture_only=capture_only)


def key(b: MacOSInteractionBackend, name: str) -> None:
    KEY_CODES["f1"] = 122
    KEY_CODES["f2"] = 120
    KEY_CODES["f9"] = 101
    b.focus_window()
    try:
        b.key_event(name, True)
        time.sleep(.1)
    finally:
        # Focus can change during the hold. Reacquire the owned window before
        # releasing, rather than leaving its key held or sending to another app.
        b.focus_window()
        b.key_event(name, False)


def check_input_resize(b: MacOSInteractionBackend, key_name: str) -> None:
    """Capture input and host-window resize after the timing windows.

    Images still need human review: successful event delivery or an AX resize
    alone does not prove that the game handled either correctly.
    """
    original = b._native_window_bounds()
    if original is None:
        raise RuntimeError('owned window disappeared before interaction check')
    key(b, key_name)
    time.sleep(2)
    b.capture('input-response')
    key(b, key_name)

    def resize(width: int, height: int) -> None:
        b.focus_window()
        b._applescript(f'''tell application "System Events"
set matches to every process whose unix id is {b.pid}
if (count of matches) is not 1 then error "owned process missing"
tell item 1 of matches
set targets to every window whose name is "Limen"
if (count of targets) is not 1 then error "ambiguous owned window"
set size of item 1 of targets to {{{width}, {height}}}
end tell
end tell''')
        time.sleep(3)

    try:
        resize(1024, 640)
        b.capture('resized')
    finally:
        resize(original[2], original[3])
    b.capture('resize-restored')


def close(b: MacOSInteractionBackend) -> None:
    """Alt-F4 needs FlagsChanged; putting an Option flag on F4 is insufficient."""
    _guest_alt_chord(b, 118)


def cycle_guest_window(b: MacOSInteractionBackend) -> None:
    """Send Alt-Tab inside the owned guest for an explicit occlusion probe."""
    _guest_alt_chord(b, 48)


def _guest_alt_chord(b: MacOSInteractionBackend, code: int) -> None:
    b.focus_window()
    b._require_frontmost()
    b.wait_for_clean_modifiers()
    b.cg.CGEventSetType.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    b.cg.CGEventSetType.restype = None
    source = b.cg.CGEventSourceCreate(-1)
    if not source:
        raise RuntimeError("could not create private input source")
    def post(code: int, down: bool, flags: int, event_type: int) -> None:
        b.focus_window()
        b._require_frontmost()
        event = b.cg.CGEventCreateKeyboardEvent(source, code, down)
        if not event:
            raise RuntimeError("could not create keyboard event")
        try:
            b.cg.CGEventSetType(event, event_type)
            b.cg.CGEventSetFlags(event, flags)
            b.cg.CGEventPost(b._HID_EVENT_TAP, event)
        finally:
            b.cf.CFRelease(event)
        time.sleep(.15)
    try:
        post(58, True, 1 << 19, 12)
        post(code, True, 1 << 19, 10)
        post(code, False, 1 << 19, 11)
    finally:
        try:
            post(58, False, 0, 12)
        finally:
            b.cf.CFRelease(source)
