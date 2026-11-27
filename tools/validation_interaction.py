#!/usr/bin/env python3
"""Bounded deterministic native-input scripting for Limen validation.

This is intentionally not a generic remote-control protocol. Scripts can only
exercise the small set of host-window/input/checkpoint operations needed by the
qualification harness, and every declared wait contributes to a hard budget.
macOS input is posted as normal CGEvents so the Limen window receives it via
the same AppKit -> HostInputEvent -> virtio-input path used by the product.
"""

from __future__ import annotations

import argparse
import ctypes
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time
from typing import Callable, Protocol


SCHEMA_VERSION = 1
MAX_ACTIONS = 64
MAX_DECLARED_WAIT_MS = 120_000
MAX_ACTION_WAIT_MS = 60_000
MAX_DELAY_MS = 10_000
MAX_TEXT_CHARS = 64
MAX_TITLE_CHARS = 128
MAX_CHECKPOINT_CHARS = 64
CHECKPOINT_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}\Z")
DHASH_RE = re.compile(r"[0-9a-f]{16}\Z")
SAFE_TEXT_RE = re.compile(r"[A-Za-z0-9 .,_+\-=/:'()]*\Z")
INPUT_WINDOW_RE = re.compile(r"^LIMEN_INPUT_WINDOW:number=(\d+)$", re.MULTILINE)
INPUT_TARGET_WINDOW_RE = re.compile(r"target_window=(\d+)")
INPUT_KEY_TARGET_WINDOW_RE = re.compile(r"target_window=(\d+):target_key=true")
INPUT_CURSOR_RE = re.compile(
    r"^LIMEN_INPUT_CURSOR:x=(\d+):y=(\d+):hot_x=(\d+):hot_y=(\d+)$",
    re.MULTILINE,
)
GUEST_GEOMETRY_RE = re.compile(r"Metal presentation: guest=(\d+)x(\d+)")

VISUAL_STATE_QUALIFICATION_ROLES = {
    "configuration-completed",
    "gameplay-scene",
    "rendering-correct",
}
VISUAL_TRANSITION_QUALIFICATION_ROLES = {"gameplay-input-response"}

KEY_CODES = {
    "return": 36,
    "tab": 48,
    "space": 49,
    "escape": 53,
    "left": 123,
    "right": 124,
    "down": 125,
    "up": 126,
    "a": 0,
    "s": 1,
    "d": 2,
    "f": 3,
    "h": 4,
    "g": 5,
    "z": 6,
    "x": 7,
    "c": 8,
    "v": 9,
    "b": 11,
    "q": 12,
    "w": 13,
    "e": 14,
    "r": 15,
    "y": 16,
    "t": 17,
    "1": 18,
    "2": 19,
    "3": 20,
    "4": 21,
    "6": 22,
    "5": 23,
    "=": 24,
    "9": 25,
    "7": 26,
    "-": 27,
    "8": 28,
    "0": 29,
    "o": 31,
    "u": 32,
    "i": 34,
    "p": 35,
    "l": 37,
    "j": 38,
    "k": 40,
    "n": 45,
    "m": 46,
}


class InteractionScriptError(ValueError):
    pass


class InteractionExecutionError(RuntimeError):
    pass


@dataclass(frozen=True)
class InteractionAction:
    kind: str
    parameters: dict[str, object]


@dataclass(frozen=True)
class InteractionScript:
    actions: tuple[InteractionAction, ...]
    declared_wait_ms: int


@dataclass(frozen=True)
class InteractionSummary:
    attempted: int
    completed: int
    window_observed: bool
    application_state_changed: bool
    checkpoints: dict[str, str]


class InteractionBackend(Protocol):
    def wait_window(self, title_contains: str | None, timeout_ms: int) -> bool: ...
    def focus_window(self) -> None: ...
    def pointer_move(self, x_milli: int, y_milli: int) -> None: ...
    def pointer_move_relative(self, dx: int, dy: int) -> None: ...
    def pointer_move_guest(
        self, x_milli: int, y_milli: int, timeout_ms: int, tolerance_px: int
    ) -> tuple[int, int]: ...
    def pointer_click(self, button: str, count: int) -> None: ...
    def key_event(self, key: str, pressed: bool) -> None: ...
    def text_input(self, text: str) -> None: ...
    def capture(self, checkpoint: str) -> tuple[Path, str]: ...
    def wait_visual_transition(
        self, checkpoint: str, timeout_ms: int, min_changed_milli: int
    ) -> int | None: ...
    def wait_visual_state(
        self,
        checkpoint: str,
        expected_dhash: str,
        timeout_ms: int,
        max_distance: int,
        expected_ahash: str | None = None,
        max_ahash_distance: int = 64,
    ) -> tuple[str, int, int | None] | None: ...
    def observe_visual_activity(
        self,
        duration_ms: int,
        sample_interval_ms: int,
        min_changed_milli: int,
        min_active_samples: int,
    ) -> dict[str, int]: ...


def load_script(path: Path) -> InteractionScript:
    try:
        document = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise InteractionScriptError(f"cannot read interaction script: {error}") from error
    return parse_script(document)


def parse_script(document: object) -> InteractionScript:
    if not isinstance(document, dict) or set(document) != {"schema_version", "actions"}:
        raise InteractionScriptError("script must contain only schema_version and actions")
    if document["schema_version"] != SCHEMA_VERSION:
        raise InteractionScriptError(f"unsupported interaction schema {document['schema_version']!r}")
    raw_actions = document["actions"]
    if not isinstance(raw_actions, list) or not raw_actions:
        raise InteractionScriptError("actions must be a non-empty list")
    if len(raw_actions) > MAX_ACTIONS:
        raise InteractionScriptError(f"script exceeds {MAX_ACTIONS} actions")

    actions: list[InteractionAction] = []
    declared_wait_ms = 0
    known_checkpoints: set[str] = set()
    for index, raw in enumerate(raw_actions):
        if not isinstance(raw, dict) or not isinstance(raw.get("action"), str):
            raise InteractionScriptError(f"action {index} must be an object with action")
        kind = raw["action"]
        params = dict(raw)
        params.pop("action")
        allowed: set[str]
        if kind == "wait-window":
            allowed = {"title_contains", "timeout_ms"}
            title = params.get("title_contains")
            if title is not None and (
                not isinstance(title, str) or not title or len(title) > MAX_TITLE_CHARS
            ):
                raise InteractionScriptError(f"action {index} has invalid title_contains")
            timeout = _bounded_int(params.get("timeout_ms", 10_000), 1, MAX_ACTION_WAIT_MS, index)
            params["timeout_ms"] = timeout
            declared_wait_ms += timeout
        elif kind == "focus-window":
            allowed = set()
        elif kind == "pointer-move":
            allowed = {"x_milli", "y_milli"}
            params["x_milli"] = _bounded_int(params.get("x_milli"), 0, 1000, index)
            params["y_milli"] = _bounded_int(params.get("y_milli"), 0, 1000, index)
        elif kind == "pointer-move-relative":
            allowed = {"dx", "dy"}
            params["dx"] = _bounded_int(params.get("dx"), -4096, 4096, index)
            params["dy"] = _bounded_int(params.get("dy"), -4096, 4096, index)
            if params["dx"] == 0 and params["dy"] == 0:
                raise InteractionScriptError(f"action {index} relative pointer move is empty")
        elif kind == "pointer-move-guest":
            allowed = {"x_milli", "y_milli", "timeout_ms", "tolerance_px"}
            params["x_milli"] = _bounded_int(params.get("x_milli"), 0, 1000, index)
            params["y_milli"] = _bounded_int(params.get("y_milli"), 0, 1000, index)
            timeout = _bounded_int(params.get("timeout_ms", 5_000), 1, 10_000, index)
            params["timeout_ms"] = timeout
            params["tolerance_px"] = _bounded_int(
                params.get("tolerance_px", 4), 0, 32, index
            )
            declared_wait_ms += timeout
        elif kind == "pointer-click":
            allowed = {"button", "count"}
            if params.get("button", "left") not in {"left", "right", "middle"}:
                raise InteractionScriptError(f"action {index} has unsupported mouse button")
            params["button"] = params.get("button", "left")
            params["count"] = _bounded_int(params.get("count", 1), 1, 2, index)
        elif kind in {"key-press", "key-release"}:
            allowed = {"key"}
            key = params.get("key")
            if key not in KEY_CODES:
                raise InteractionScriptError(f"action {index} has unsupported key {key!r}")
        elif kind == "text-input":
            allowed = {"text"}
            text = params.get("text")
            if (
                not isinstance(text, str)
                or not text
                or len(text) > MAX_TEXT_CHARS
                or not SAFE_TEXT_RE.fullmatch(text)
            ):
                raise InteractionScriptError(f"action {index} has unsafe text input")
        elif kind == "delay":
            allowed = {"duration_ms"}
            duration = _bounded_int(params.get("duration_ms"), 0, MAX_DELAY_MS, index)
            params["duration_ms"] = duration
            declared_wait_ms += duration
        elif kind == "capture":
            allowed = {"checkpoint"}
            checkpoint = _checkpoint(params.get("checkpoint"), index)
            if checkpoint in known_checkpoints:
                raise InteractionScriptError(f"action {index} reuses checkpoint {checkpoint!r}")
            known_checkpoints.add(checkpoint)
        elif kind == "wait-visual-state":
            allowed = {
                "checkpoint",
                "dhash",
                "ahash",
                "max_distance",
                "max_ahash_distance",
                "timeout_ms",
                "qualification_role",
                "qualification_roles",
            }
            checkpoint = _checkpoint(params.get("checkpoint"), index)
            if checkpoint in known_checkpoints:
                raise InteractionScriptError(f"action {index} reuses checkpoint {checkpoint!r}")
            known_checkpoints.add(checkpoint)
            expected_dhash = params.get("dhash")
            if not isinstance(expected_dhash, str) or not DHASH_RE.fullmatch(expected_dhash):
                raise InteractionScriptError(f"action {index} has invalid dhash")
            expected_ahash = params.get("ahash")
            if expected_ahash is not None and (
                not isinstance(expected_ahash, str) or not DHASH_RE.fullmatch(expected_ahash)
            ):
                raise InteractionScriptError(f"action {index} has invalid ahash")
            timeout = _bounded_int(
                params.get("timeout_ms", 10_000), 1, MAX_ACTION_WAIT_MS, index
            )
            params["timeout_ms"] = timeout
            params["max_distance"] = _bounded_int(
                params.get("max_distance", 4), 0, 64, index
            )
            params["max_ahash_distance"] = _bounded_int(
                params.get("max_ahash_distance", 4), 0, 64, index
            )
            role = params.get("qualification_role")
            if role is not None and role not in VISUAL_STATE_QUALIFICATION_ROLES:
                raise InteractionScriptError(
                    f"action {index} has unsupported visual-state qualification_role {role!r}"
                )
            roles = params.get("qualification_roles")
            if role is not None and roles is not None:
                raise InteractionScriptError(
                    f"action {index} cannot set both qualification_role and qualification_roles"
                )
            if roles is not None:
                if (
                    not isinstance(roles, list)
                    or not roles
                    or any(
                        not isinstance(item, str)
                        or item not in VISUAL_STATE_QUALIFICATION_ROLES
                        for item in roles
                    )
                    or len(roles) != len(set(roles))
                ):
                    raise InteractionScriptError(
                        f"action {index} has invalid visual-state qualification_roles"
                    )
            declared_wait_ms += timeout
        elif kind == "wait-visual-transition":
            allowed = {
                "checkpoint",
                "timeout_ms",
                "min_changed_milli",
                "qualification_role",
            }
            checkpoint = _checkpoint(params.get("checkpoint"), index)
            if checkpoint not in known_checkpoints:
                raise InteractionScriptError(
                    f"action {index} references unknown checkpoint {checkpoint!r}"
                )
            timeout = _bounded_int(params.get("timeout_ms", 10_000), 1, MAX_ACTION_WAIT_MS, index)
            params["timeout_ms"] = timeout
            params["min_changed_milli"] = _bounded_int(
                params.get("min_changed_milli", 50), 1, 1000, index
            )
            role = params.get("qualification_role")
            if role is not None and role not in VISUAL_TRANSITION_QUALIFICATION_ROLES:
                raise InteractionScriptError(
                    f"action {index} has unsupported visual-transition qualification_role {role!r}"
                )
            declared_wait_ms += timeout
        elif kind == "observe-visual-activity":
            allowed = {
                "duration_ms",
                "sample_interval_ms",
                "min_changed_milli",
                "min_active_samples",
            }
            duration = _bounded_int(params.get("duration_ms"), 1_000, 30_000, index)
            interval = _bounded_int(
                params.get("sample_interval_ms", 500), 100, 2_000, index
            )
            params["duration_ms"] = duration
            params["sample_interval_ms"] = interval
            params["min_changed_milli"] = _bounded_int(
                params.get("min_changed_milli", 2), 1, 1000, index
            )
            max_samples = max(1, duration // interval)
            params["min_active_samples"] = _bounded_int(
                params.get("min_active_samples", 2), 1, max_samples, index
            )
            declared_wait_ms += duration
        else:
            raise InteractionScriptError(f"action {index} uses unsupported operation {kind!r}")
        unexpected = set(params) - allowed
        if unexpected:
            raise InteractionScriptError(
                f"action {index} has unsupported fields: {', '.join(sorted(unexpected))}"
            )
        actions.append(InteractionAction(kind, params))

    if declared_wait_ms > MAX_DECLARED_WAIT_MS:
        raise InteractionScriptError(
            f"script declares {declared_wait_ms} ms of waits; maximum is {MAX_DECLARED_WAIT_MS}"
        )
    return InteractionScript(tuple(actions), declared_wait_ms)


def _bounded_int(value: object, minimum: int, maximum: int, index: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
        raise InteractionScriptError(
            f"action {index} requires an integer in [{minimum}, {maximum}]"
        )
    return value


def _checkpoint(value: object, index: int) -> str:
    if not isinstance(value, str) or not CHECKPOINT_RE.fullmatch(value):
        raise InteractionScriptError(f"action {index} has invalid checkpoint name")
    return value


class JsonlRecorder:
    def __init__(self, path: Path):
        self.path = path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("")

    def record(self, sequence: int, action: str, status: str, **detail: object) -> None:
        record = {
            "schema_version": SCHEMA_VERSION,
            "sequence": sequence,
            "action": action,
            "status": status,
            "timestamp_utc": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "monotonic_ns": time.monotonic_ns(),
            "detail": detail,
        }
        with self.path.open("a") as stream:
            stream.write(json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n")


def execute_script(
    script: InteractionScript,
    backend: InteractionBackend,
    recorder: JsonlRecorder,
    *,
    sleep: Callable[[float], None] = time.sleep,
) -> InteractionSummary:
    attempted = completed = 0
    window_observed = False
    state_changed = False
    checkpoints: dict[str, str] = {}
    for sequence, action in enumerate(script.actions):
        attempted += 1
        recorder.record(sequence, action.kind, "started", **action.parameters)
        try:
            detail: dict[str, object] = {}
            p = action.parameters
            if action.kind == "wait-window":
                if not backend.wait_window(
                    p.get("title_contains") if isinstance(p.get("title_contains"), str) else None,
                    int(p["timeout_ms"]),
                ):
                    raise InteractionExecutionError("window wait timed out")
                window_observed = True
            elif action.kind == "focus-window":
                backend.focus_window()
            elif action.kind == "pointer-move":
                backend.pointer_move(int(p["x_milli"]), int(p["y_milli"]))
            elif action.kind == "pointer-move-relative":
                backend.pointer_move_relative(int(p["dx"]), int(p["dy"]))
            elif action.kind == "pointer-move-guest":
                cursor_x, cursor_y = backend.pointer_move_guest(
                    int(p["x_milli"]),
                    int(p["y_milli"]),
                    int(p["timeout_ms"]),
                    int(p["tolerance_px"]),
                )
                detail["cursor_x"] = cursor_x
                detail["cursor_y"] = cursor_y
                detail["guest_cursor_feedback"] = True
            elif action.kind == "pointer-click":
                backend.pointer_click(str(p["button"]), int(p["count"]))
            elif action.kind == "key-press":
                backend.key_event(str(p["key"]), True)
            elif action.kind == "key-release":
                backend.key_event(str(p["key"]), False)
            elif action.kind == "text-input":
                backend.text_input(str(p["text"]))
            elif action.kind == "delay":
                sleep(int(p["duration_ms"]) / 1000.0)
            elif action.kind == "capture":
                _path, digest = backend.capture(str(p["checkpoint"]))
                checkpoints[str(p["checkpoint"])] = digest
                detail["checkpoint"] = str(p["checkpoint"])
                detail["sha256"] = digest
            elif action.kind == "wait-visual-state":
                result = backend.wait_visual_state(
                    str(p["checkpoint"]),
                    str(p["dhash"]),
                    int(p["timeout_ms"]),
                    int(p["max_distance"]),
                    str(p["ahash"]) if isinstance(p.get("ahash"), str) else None,
                    int(p["max_ahash_distance"]),
                )
                if result is None:
                    raise InteractionExecutionError("visual state wait timed out")
                digest, distance, ahash_distance = result
                checkpoints[str(p["checkpoint"])] = digest
                detail["checkpoint"] = str(p["checkpoint"])
                detail["sha256"] = digest
                detail["dhash"] = str(p["dhash"])
                detail["distance"] = distance
                if isinstance(p.get("ahash"), str):
                    detail["ahash"] = str(p["ahash"])
                    detail["ahash_distance"] = ahash_distance
                if isinstance(p.get("qualification_role"), str):
                    detail["qualification_role"] = str(p["qualification_role"])
                if isinstance(p.get("qualification_roles"), list):
                    detail["qualification_roles"] = list(p["qualification_roles"])
            elif action.kind == "wait-visual-transition":
                changed = backend.wait_visual_transition(
                    str(p["checkpoint"]),
                    int(p["timeout_ms"]),
                    int(p["min_changed_milli"]),
                )
                if changed is None:
                    raise InteractionExecutionError("visual transition wait timed out")
                state_changed = True
                detail["checkpoint"] = str(p["checkpoint"])
                detail["changed_milli"] = changed
                if isinstance(p.get("qualification_role"), str):
                    detail["qualification_role"] = str(p["qualification_role"])
            elif action.kind == "observe-visual-activity":
                detail.update(
                    backend.observe_visual_activity(
                        int(p["duration_ms"]),
                        int(p["sample_interval_ms"]),
                        int(p["min_changed_milli"]),
                        int(p["min_active_samples"]),
                    )
                )
            else:  # pragma: no cover - parser makes this unreachable
                raise AssertionError(action.kind)
            completed += 1
            recorder.record(sequence, action.kind, "completed", **detail)
        except Exception as error:
            recorder.record(sequence, action.kind, "failed", error=str(error))
            if isinstance(error, InteractionExecutionError):
                raise
            raise InteractionExecutionError(
                f"interaction action {sequence} ({action.kind}) failed: {error}"
            ) from error
    return InteractionSummary(attempted, completed, window_observed, state_changed, checkpoints)


class _CGPoint(ctypes.Structure):
    _fields_ = [("x", ctypes.c_double), ("y", ctypes.c_double)]


class _CGSize(ctypes.Structure):
    _fields_ = [("width", ctypes.c_double), ("height", ctypes.c_double)]


class _CGRect(ctypes.Structure):
    _fields_ = [("origin", _CGPoint), ("size", _CGSize)]


class MacOSInteractionBackend:
    """Post normal macOS host events to one focused Limen VMM window.

    This intentionally uses CoreGraphics rather than PyObjC so the harness has
    no Homebrew/Python-module dependency. The backend first focuses the exact
    VMM process, then posts at the system HID event tap so WindowServer assigns
    the normal target window and AppKit receives the same event class as real
    host input. Events are never injected into Wine, X11, or the guest directly.
    """

    _HID_EVENT_TAP = 0
    _MOUSE_EVENT_DELTA_X = 4
    _MOUSE_EVENT_DELTA_Y = 5
    _MOUSE_MOVED = 5
    _LEFT_DOWN, _LEFT_UP = 1, 2
    _RIGHT_DOWN, _RIGHT_UP = 3, 4
    _OTHER_DOWN, _OTHER_UP = 25, 26
    _LEFT_BUTTON, _RIGHT_BUTTON, _CENTER_BUTTON = 0, 1, 2

    def __init__(self, pid: int, capture_dir: Path, host_log: Path | None = None,
                 *, capture_only: bool = False):
        self.pid = pid
        self.capture_only = capture_only
        self.capture_dir = capture_dir.resolve()
        self.host_log = host_log.resolve() if host_log is not None else None
        self.capture_dir.mkdir(parents=True, exist_ok=True)
        self.checkpoints: dict[str, Path] = {}
        self.current_point: tuple[float, float] | None = None
        self.cg = ctypes.CDLL(
            "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics"
        )
        self.cf = ctypes.CDLL(
            "/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"
        )
        self.cg.CGEventCreateMouseEvent.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            _CGPoint,
            ctypes.c_uint32,
        ]
        self.cg.CGEventCreateMouseEvent.restype = ctypes.c_void_p
        self.cg.CGEventCreateKeyboardEvent.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint16,
            ctypes.c_bool,
        ]
        self.cg.CGEventCreateKeyboardEvent.restype = ctypes.c_void_p
        self.cg.CGEventPost.argtypes = [ctypes.c_uint32, ctypes.c_void_p]
        self.cg.CGEventPost.restype = None
        self.cg.CGEventSetIntegerValueField.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint32,
            ctypes.c_int64,
        ]
        self.cg.CGEventSetIntegerValueField.restype = None
        self.cg.CGEventKeyboardSetUnicodeString.argtypes = [
            ctypes.c_void_p,
            ctypes.c_size_t,
            ctypes.POINTER(ctypes.c_uint16),
        ]
        self.cg.CGEventKeyboardSetUnicodeString.restype = None
        self.cg.CGWindowListCopyWindowInfo.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
        self.cg.CGWindowListCopyWindowInfo.restype = ctypes.c_void_p
        self.cg.CGRectMakeWithDictionaryRepresentation.argtypes = [
            ctypes.c_void_p,
            ctypes.POINTER(_CGRect),
        ]
        self.cg.CGRectMakeWithDictionaryRepresentation.restype = ctypes.c_bool
        self.cf.CFArrayGetCount.argtypes = [ctypes.c_void_p]
        self.cf.CFArrayGetCount.restype = ctypes.c_long
        self.cf.CFArrayGetValueAtIndex.argtypes = [ctypes.c_void_p, ctypes.c_long]
        self.cf.CFArrayGetValueAtIndex.restype = ctypes.c_void_p
        self.cf.CFDictionaryGetValue.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
        self.cf.CFDictionaryGetValue.restype = ctypes.c_void_p
        if not capture_only and hasattr(self.cg, "CGPreflightPostEventAccess"):
            self.cg.CGPreflightPostEventAccess.argtypes = []
            self.cg.CGPreflightPostEventAccess.restype = ctypes.c_bool
            if not self.cg.CGPreflightPostEventAccess():
                raise InteractionExecutionError(
                    "macOS denied synthetic host-event posting; grant Input Monitoring/Accessibility "
                    "before running deterministic validation"
                )
        self.cf.CFRelease.argtypes = [ctypes.c_void_p]
        self.cf.CFRelease.restype = None
        self.cg.CGEventSourceCreate.argtypes = [ctypes.c_int32]
        self.cg.CGEventSourceCreate.restype = ctypes.c_void_p
        self.cg.CGEventSourceFlagsState.argtypes = [ctypes.c_int32]
        self.cg.CGEventSourceFlagsState.restype = ctypes.c_uint64
        self.cg.CGEventSetFlags.argtypes = [ctypes.c_void_p, ctypes.c_uint64]
        self.cg.CGEventSetFlags.restype = None
        self.cg.CGEventGetFlags.argtypes = [ctypes.c_void_p]
        self.cg.CGEventGetFlags.restype = ctypes.c_uint64
        self.cf.CFNumberGetValue.argtypes = [ctypes.c_void_p, ctypes.c_int32, ctypes.c_void_p]
        self.cf.CFNumberGetValue.restype = ctypes.c_bool
        self.cf.CFBooleanGetValue.argtypes = [ctypes.c_void_p]
        self.cf.CFBooleanGetValue.restype = ctypes.c_bool

    def _record_native(self, stage: str, **details: object) -> None:
        with (self.capture_dir / "native-events.jsonl").open("a") as stream:
            stream.write(json.dumps({"stage": stage, "timestamp_utc": datetime.now(timezone.utc).isoformat(),
                                     "monotonic_ns": time.monotonic_ns(), "pid": self.pid, **details}) + "\n")

    def _native_window_number(self) -> int:
        if self.host_log is None:
            raise InteractionExecutionError(
                "exact Limen window capture requires the host trace log"
            )
        try:
            text = self.host_log.read_text(errors="replace")
        except OSError as error:
            raise InteractionExecutionError(
                f"cannot read Limen host trace log: {error}"
            ) from error
        matches = INPUT_WINDOW_RE.findall(text)
        if matches:
            return int(matches[-1])
        fallback = INPUT_TARGET_WINDOW_RE.findall(text)
        if fallback:
            return int(fallback[-1])
        raise InteractionExecutionError(
            "Limen host trace has not reported its native window number yet"
        )

    def _trace_text(self) -> str:
        if self.host_log is None:
            raise InteractionExecutionError("input feedback requires the Limen host trace log")
        try:
            return self.host_log.read_text(errors="replace")
        except OSError as error:
            raise InteractionExecutionError(
                f"cannot read Limen host trace log: {error}"
            ) from error

    def _native_window_info(self) -> dict[str, object] | None:
        """Read the exact VMM window bounds from WindowServer by its logged ID.

        Accessibility can transiently expose the VMM process before its AX
        window list is populated. The presentation layer already logs the
        authoritative NSWindow number, so use that exact identity as a fallback
        rather than treating an AX timing race as a game-validation failure.
        """
        try:
            window_number = self._native_window_number()
        except InteractionExecutionError:
            return None
        # kCGWindowListOptionIncludingWindow. Restricting the query to the exact
        # logged window ID avoids accepting an unrelated process/window.
        windows = self.cg.CGWindowListCopyWindowInfo(1 << 3, window_number)
        if not windows:
            return None
        try:
            if self.cf.CFArrayGetCount(windows) < 1:
                return None
            def value(info, name):
                key = ctypes.c_void_p.in_dll(self.cg, name).value
                return self.cf.CFDictionaryGetValue(info, ctypes.c_void_p(key))

            def number(info, name):
                result = ctypes.c_int64()
                entry = value(info, name)
                if not entry or not self.cf.CFNumberGetValue(entry, 4, ctypes.byref(result)):
                    return None
                return result.value

            info = None
            for index in range(self.cf.CFArrayGetCount(windows)):
                candidate = self.cf.CFArrayGetValueAtIndex(windows, index)
                if number(candidate, "kCGWindowNumber") == window_number:
                    info = candidate
                    break
            if info is None or number(info, "kCGWindowOwnerPID") != self.pid:
                return None
            bounds_key = ctypes.c_void_p.in_dll(self.cg, "kCGWindowBounds").value
            if not bounds_key:
                return None
            bounds = self.cf.CFDictionaryGetValue(info, ctypes.c_void_p(bounds_key))
            if not bounds:
                return None
            rect = _CGRect()
            if not self.cg.CGRectMakeWithDictionaryRepresentation(bounds, ctypes.byref(rect)):
                return None
            width = round(rect.size.width)
            height = round(rect.size.height)
            if width < 64 or height < 64:
                return None
            onscreen = value(info, "kCGWindowIsOnscreen")
            return {"window_number": window_number, "owner_pid": self.pid,
                    "onscreen": bool(onscreen and self.cf.CFBooleanGetValue(onscreen)),
                    "bounds": (round(rect.origin.x), round(rect.origin.y), width, height)}
        finally:
            self.cf.CFRelease(windows)

    def _native_window_bounds(self) -> tuple[int, int, int, int] | None:
        info = self._native_window_info()
        return info["bounds"] if info is not None else None

    def _guest_geometry(self) -> tuple[int, int]:
        matches = GUEST_GEOMETRY_RE.findall(self._trace_text())
        if not matches:
            raise InteractionExecutionError("Limen host trace has no guest display geometry")
        width, height = matches[-1]
        return int(width), int(height)

    def _guest_cursor(self) -> tuple[int, int] | None:
        matches = INPUT_CURSOR_RE.findall(self._trace_text())
        if not matches:
            return None
        x, y, _hot_x, _hot_y = matches[-1]
        return int(x), int(y)

    def _capture_exact_window(self, output: Path) -> None:
        window_number = self._native_window_number()
        for attempt in range(3):
            info = self._native_window_info()
            self._record_native("capture-window", attempt=attempt, window=info)
            if info is None or info["window_number"] != window_number:
                raise InteractionExecutionError(f"exact Limen window {window_number} no longer belongs to pid {self.pid}")
            output.unlink(missing_ok=True)
            if not info["onscreen"]:
                if not getattr(self, 'allow_capture_focus', True):
                    raise InteractionExecutionError('background capture refused to raise an offscreen window')
                self.focus_window()
                time.sleep(0.15)
                continue
            result = subprocess.run(["/usr/sbin/screencapture", "-x", "-o", f"-l{window_number}", str(output)],
                                    capture_output=True, text=True, check=False, timeout=10)
            after = self._native_window_info()
            self._record_native("capture-result", attempt=attempt, raw_exit_status=result.returncode,
                                stderr=result.stderr, window=after)
            if (result.returncode == 0 and output.is_file() and output.stat().st_size
                    and after is not None and after["window_number"] == window_number):
                if not after["onscreen"]:
                    continue
                return
            if attempt < 2:
                if not getattr(self, 'allow_capture_focus', True):
                    raise InteractionExecutionError('background capture failed; focus retry disabled')
                self.focus_window()
                time.sleep(0.15)
        raise InteractionExecutionError(f"exact Limen window {window_number} capture failed after 3 attempts; see native-events.jsonl")

    def _applescript(self, body: str) -> str:
        result = subprocess.run(
            ["/usr/bin/osascript", "-e", body],
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
        if result.returncode:
            raise InteractionExecutionError(
                result.stderr.strip() or "System Events rejected window automation"
            )
        return result.stdout.strip()

    def _appkit_script(self, body: str) -> str:
        result = subprocess.run(["/usr/bin/osascript", "-l", "JavaScript", "-e", 'ObjC.import("AppKit"); ' + body],
                                check=False, capture_output=True, text=True, timeout=5)
        if result.returncode:
            raise InteractionExecutionError(result.stderr.strip() or "AppKit process query failed")
        return result.stdout.strip()

    def _window(self, title_contains: str | None = None) -> tuple[int, int, int, int, str] | None:
        output = self._applescript(
            f'''tell application "System Events"
set matches to every process whose unix id is {self.pid}
if (count of matches) is 0 then return ""
tell item 1 of matches
    if (count of windows) is 0 then return ""
    set wp to position of window 1
    set ws to size of window 1
    set wn to name of window 1
    return (item 1 of wp as text) & tab & (item 2 of wp as text) & tab & (item 1 of ws as text) & tab & (item 2 of ws as text) & tab & wn
end tell
end tell'''
        )
        if not output:
            if title_contains is not None:
                return None
            native = self._native_window_bounds()
            if native is None:
                return None
            return (*native, "")
        parts = output.split("\t", 4)
        if len(parts) != 5:
            raise InteractionExecutionError(f"unexpected Limen window metadata: {output!r}")
        window = int(parts[0]), int(parts[1]), int(parts[2]), int(parts[3]), parts[4]
        if title_contains is not None and title_contains.casefold() not in window[4].casefold():
            return None
        if window[2] < 64 or window[3] < 64:
            return None
        return window

    def wait_window(self, title_contains: str | None, timeout_ms: int) -> bool:
        deadline = time.monotonic() + timeout_ms / 1000.0
        while time.monotonic() < deadline:
            if self._window(title_contains) is not None:
                return True
            time.sleep(0.05)
        return False

    def _require_input_enabled(self) -> None:
        if getattr(self, 'capture_only', False):
            raise InteractionExecutionError('capture-only diagnostic cannot focus or post input')

    def focus_window(self) -> None:
        self._require_input_enabled()
        try:
            self._require_frontmost()
            return
        except InteractionExecutionError:
            pass
        self._appkit_script(f"$.NSRunningApplication.runningApplicationWithProcessIdentifier({self.pid}).activateWithOptions(3)")
        self._applescript(
            f'''tell application "System Events"
set matches to every process whose unix id is {self.pid}
if (count of matches) is 0 then error "Limen process not found"
tell item 1 of matches
    set frontmost to true
    if (count of windows) is greater than 0 then perform action "AXRaise" of window 1
end tell
end tell'''
        )
        deadline = time.monotonic() + 2
        while True:
            try:
                self._require_frontmost()
                return
            except InteractionExecutionError:
                if time.monotonic() >= deadline:
                    raise
                self._appkit_script(f"$.NSRunningApplication.runningApplicationWithProcessIdentifier({self.pid}).activateWithOptions(3)")
                time.sleep(0.05)

    def _trace_reports_key_window(self, text: str | None = None) -> bool:
        try:
            window_number = self._native_window_number()
        except InteractionExecutionError:
            return False
        trace = self._trace_text() if text is None else text
        matches = INPUT_KEY_TARGET_WINDOW_RE.findall(trace)
        return bool(matches) and int(matches[-1]) == window_number

    def _require_frontmost(self) -> None:
        # System Events returns false for some foreground unbundled VMMs.
        # NSWorkspace gives the actual current application, not stale input logs.
        output = self._appkit_script("$.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier")
        self._record_native("foreground", observed_pid=output)
        if output == str(self.pid):
            self._foreground_last_interruption_pid = None
        elif output != getattr(self, '_foreground_last_interruption_pid', None):
            # Metadata only: never capture the other application's pixels.
            details = self._appkit_script('''JSON.stringify((function () {
var app = $.NSWorkspace.sharedWorkspace.frontmostApplication;
return {pid: Number(app.processIdentifier), name: ObjC.unwrap(app.localizedName),
bundle_id: app.bundleIdentifier ? ObjC.unwrap(app.bundleIdentifier) : null};
})())''')
            try:
                application = json.loads(details)
            except ValueError:
                application = {"unavailable": details}
            try:
                window = self._applescript('''tell application "System Events"
set targets to every process whose frontmost is true
if (count of targets) is 1 then
tell item 1 of targets
if (count of windows) > 0 then return name of front window
end tell
end if
return ""
end tell''')
            except InteractionExecutionError as error:
                window = str(error)
            self._record_native("foreground-interruption", application=application,
                                window_title_sha256=hashlib.sha256(window.encode()).hexdigest(),
                                window_title_length=len(window))
            self._foreground_last_interruption_pid = output
        if output != str(self.pid):
            raise InteractionExecutionError(
                f"Limen VMM pid {self.pid} is not frontmost; refusing to post validation input"
            )

    def _point(self, x_milli: int, y_milli: int) -> tuple[float, float]:
        window = self._native_window_bounds()
        if window is None:
            raise InteractionExecutionError("Limen window is not mapped")
        x0, y0, width, height = window
        x = x0 + min(width - 1, max(0, round(width * x_milli / 1000.0)))
        y = y0 + min(height - 1, max(0, round(height * y_milli / 1000.0)))
        self._record_native("pointer-target", window_number=self._native_window_number(), bounds=window, point=(x, y))
        return x, y

    def _post_mouse(self, event_type: int, point: tuple[float, float], button: int) -> None:
        self._require_input_enabled()
        event = self.cg.CGEventCreateMouseEvent(None, event_type, _CGPoint(*point), button)
        if not event:
            raise InteractionExecutionError("CGEventCreateMouseEvent returned null")
        try:
            self.cg.CGEventSetFlags(event, 0)
            self.cg.CGEventPost(self._HID_EVENT_TAP, event)
        finally:
            self.cf.CFRelease(event)

    def pointer_move(self, x_milli: int, y_milli: int) -> None:
        # Moving the system pointer over the exact WindowServer bounds is safe
        # before the window becomes key. The following click must prove, via
        # fresh Limen host feedback, that the product received focus.
        point = self._point(x_milli, y_milli)
        self._post_mouse(self._MOUSE_MOVED, point, self._LEFT_BUTTON)
        self.current_point = point

    def pointer_move_relative(self, dx: int, dy: int) -> None:
        self._require_frontmost()
        point = self.current_point if self.current_point is not None else self._point(500, 500)
        event = self.cg.CGEventCreateMouseEvent(
            None, self._MOUSE_MOVED, _CGPoint(*point), self._LEFT_BUTTON
        )
        if not event:
            raise InteractionExecutionError("CGEventCreateMouseEvent returned null")
        try:
            self.cg.CGEventSetIntegerValueField(event, self._MOUSE_EVENT_DELTA_X, dx)
            self.cg.CGEventSetIntegerValueField(event, self._MOUSE_EVENT_DELTA_Y, dy)
            self.cg.CGEventPost(self._HID_EVENT_TAP, event)
        finally:
            self.cf.CFRelease(event)

    def pointer_move_guest(
        self, x_milli: int, y_milli: int, timeout_ms: int, tolerance_px: int
    ) -> tuple[int, int]:
        self._require_frontmost()
        width, height = self._guest_geometry()
        target_x = min(width - 1, max(0, round((width - 1) * x_milli / 1000.0)))
        target_y = min(height - 1, max(0, round((height - 1) * y_milli / 1000.0)))
        deadline = time.monotonic() + timeout_ms / 1000.0
        previous: tuple[int, int] | None = None
        stagnant = 0
        while time.monotonic() < deadline:
            cursor = self._guest_cursor()
            if cursor is None:
                time.sleep(0.05)
                continue
            error_x = target_x - cursor[0]
            error_y = target_y - cursor[1]
            if abs(error_x) <= tolerance_px and abs(error_y) <= tolerance_px:
                return cursor
            if cursor == previous:
                stagnant += 1
            else:
                stagnant = 0
            previous = cursor
            # Keep each host delta modest so libinput acceleration cannot turn
            # one corrective step into another large overshoot. If the guest
            # cursor has not reacted, briefly increase the cap while remaining
            # far below the parser's raw-relative bound.
            cap = 192 if stagnant >= 3 else 96
            step_x = max(-cap, min(cap, error_x))
            step_y = max(-cap, min(cap, error_y))
            if step_x == 0 and step_y == 0:
                return cursor
            self.pointer_move_relative(step_x, step_y)
            time.sleep(0.05)
        cursor = self._guest_cursor()
        raise InteractionExecutionError(
            "guest cursor did not reach requested validation target "
            f"({target_x},{target_y}) within {timeout_ms} ms; last={cursor}"
        )

    def pointer_click(self, button: str, count: int) -> None:
        # The preceding normal mouse move is allowed to bootstrap focus. Once
        # Limen has reported its exact native window as key, retain the old
        # settle-before-click guard. The following visual checkpoint proves
        # whether the application actually consumed the click.
        self.focus_window()
        self._require_frontmost()
        if self.current_point is None:
            self.pointer_move(500, 500)
        assert self.current_point is not None
        types = {
            "left": (self._LEFT_DOWN, self._LEFT_UP, self._LEFT_BUTTON),
            "right": (self._RIGHT_DOWN, self._RIGHT_UP, self._RIGHT_BUTTON),
            "middle": (self._OTHER_DOWN, self._OTHER_UP, self._CENTER_BUTTON),
        }
        down, up, code = types[button]
        for _ in range(count):
            self._post_mouse(down, self.current_point, code)
            self._post_mouse(up, self.current_point, code)

    def wait_for_clean_modifiers(self, timeout: float = 5.0) -> tuple[int, int]:
        """Wait for the player's modifiers to clear without releasing their keys.

        Keep checking ownership while waiting. A timeout is an explicit failed
        interaction, with the observed flags saved in native-events.jsonl.
        """
        if timeout < 0:
            raise ValueError("modifier timeout must be nonnegative")
        start = time.monotonic()
        mask = (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20)
        waited = False
        while True:
            self._require_frontmost()
            session_flags = self.cg.CGEventSourceFlagsState(0)
            hid_flags = self.cg.CGEventSourceFlagsState(1)
            if not (session_flags | hid_flags) & mask:
                self._record_native("modifier-wait-clean", session_flags=session_flags,
                                    hid_flags=hid_flags, waited=waited,
                                    elapsed_seconds=time.monotonic() - start)
                return session_flags, hid_flags
            elapsed = time.monotonic() - start
            if not waited or elapsed >= timeout:
                self._record_native("modifier-wait", session_flags=session_flags,
                                    hid_flags=hid_flags, elapsed_seconds=elapsed,
                                    timeout_seconds=timeout)
            waited = True
            if elapsed >= timeout:
                raise InteractionExecutionError(
                    f"host modifiers are held after {timeout:g}s; "
                    f"session_flags={session_flags:#x}, hid_flags={hid_flags:#x}; "
                    "refusing ambiguous validation key"
                )
            time.sleep(min(0.05, timeout - elapsed))

    def key_event(self, key: str, pressed: bool) -> None:
        self._require_input_enabled()
        if pressed:
            self.focus_window()
        self._require_frontmost()
        # A null source inherits live desktop modifiers. Alt can turn WM_KEYDOWN
        # into WM_SYSKEYDOWN; host chords can move/hide the window before capture.
        session_flags, hid_flags = self.wait_for_clean_modifiers()
        self._record_native("key-modifiers", key=key, pressed=pressed,
                            session_flags=session_flags, hid_flags=hid_flags)
        source = self.cg.CGEventSourceCreate(-1)  # kCGEventSourceStatePrivate
        if not source:
            raise InteractionExecutionError("CGEventSourceCreate returned null")
        event = self.cg.CGEventCreateKeyboardEvent(source, KEY_CODES[key], pressed)
        if not event:
            self.cf.CFRelease(source)
            raise InteractionExecutionError("CGEventCreateKeyboardEvent returned null")
        try:
            self.cg.CGEventSetFlags(event, 0)
            self._record_native("key-generated", key=key, pressed=pressed, key_code=KEY_CODES[key],
                                event_flags=self.cg.CGEventGetFlags(event), source_state="private")
            self.cg.CGEventPost(self._HID_EVENT_TAP, event)
        finally:
            self.cf.CFRelease(event)
            self.cf.CFRelease(source)

    def text_input(self, text: str) -> None:
        self._require_input_enabled()
        self._require_frontmost()
        encoded = text.encode("utf-16-le")
        units = (ctypes.c_uint16 * (len(encoded) // 2)).from_buffer_copy(encoded)
        for pressed in (True, False):
            event = self.cg.CGEventCreateKeyboardEvent(None, 0, pressed)
            if not event:
                raise InteractionExecutionError("CGEventCreateKeyboardEvent returned null")
            try:
                self.cg.CGEventKeyboardSetUnicodeString(event, len(units), units)
                self.cg.CGEventPost(self._HID_EVENT_TAP, event)
            finally:
                self.cf.CFRelease(event)

    def capture(self, checkpoint: str) -> tuple[Path, str]:
        mapped = (self._native_window_info() if getattr(self, 'capture_only', False)
                  else self._window())
        if mapped is None:
            raise InteractionExecutionError("cannot capture an unmapped Limen window")
        output = self.capture_dir / f"{checkpoint}.png"
        self._capture_exact_window(output)
        digest = hashlib.sha256(output.read_bytes()).hexdigest()
        self.checkpoints[checkpoint] = output
        return output, digest

    def wait_visual_transition(
        self, checkpoint: str, timeout_ms: int, min_changed_milli: int
    ) -> int | None:
        from PIL import Image, ImageChops

        baseline_path = self.checkpoints.get(checkpoint)
        if baseline_path is None:
            raise InteractionExecutionError(f"checkpoint {checkpoint!r} was not captured")
        with Image.open(baseline_path) as image:
            baseline = image.convert("L").resize((64, 64))
        deadline = time.monotonic() + timeout_ms / 1000.0
        while time.monotonic() < deadline:
            with tempfile.NamedTemporaryFile(suffix=".png", dir=self.capture_dir, delete=False) as temp:
                candidate_path = Path(temp.name)
            try:
                if self._window() is None:
                    raise InteractionExecutionError("Limen window disappeared")
                self._capture_exact_window(candidate_path)
                with Image.open(candidate_path) as image:
                    candidate = image.convert("L").resize((64, 64))
                difference = ImageChops.difference(baseline, candidate)
                changed = sum(1 for value in difference.getdata() if value >= 12)
                changed_milli = changed * 1000 // (64 * 64)
                if changed_milli >= min_changed_milli:
                    return changed_milli
            finally:
                candidate_path.unlink(missing_ok=True)
            time.sleep(0.1)
        return None

    def _guest_visual_image(self, path: Path):
        from PIL import Image

        width, height = self._guest_geometry()
        with Image.open(path) as source:
            image = source.convert("L")
            if image.width < width or image.height < height:
                raise InteractionExecutionError(
                    "captured Limen window is smaller than the reported guest display"
                )
            left = max(0, (image.width - width) // 2)
            top = image.height - height
            return image.crop((left, top, left + width, top + height)).copy()

    @staticmethod
    def _dhash(image) -> str:
        reduced = image.resize((9, 8))
        pixels = list(reduced.getdata())
        bits = 0
        for y in range(8):
            for x in range(8):
                bits = (bits << 1) | int(
                    pixels[y * 9 + x] > pixels[y * 9 + x + 1]
                )
        return f"{bits:016x}"

    @staticmethod
    def _ahash(image) -> str:
        reduced = image.resize((8, 8))
        pixels = list(reduced.getdata())
        average = sum(pixels) / len(pixels)
        bits = 0
        for value in pixels:
            bits = (bits << 1) | int(value >= average)
        return f"{bits:016x}"

    def wait_visual_state(
        self,
        checkpoint: str,
        expected_dhash: str,
        timeout_ms: int,
        max_distance: int,
        expected_ahash: str | None = None,
        max_ahash_distance: int = 64,
    ) -> tuple[str, int, int | None] | None:
        deadline = time.monotonic() + timeout_ms / 1000.0
        while time.monotonic() < deadline:
            with tempfile.NamedTemporaryFile(
                suffix=".png", dir=self.capture_dir, delete=False
            ) as temp:
                candidate_path = Path(temp.name)
            keep = False
            try:
                if self._window() is None:
                    raise InteractionExecutionError("Limen window disappeared")
                self._capture_exact_window(candidate_path)
                image = self._guest_visual_image(candidate_path)
                observed = self._dhash(image)
                distance = (
                    int(observed, 16) ^ int(expected_dhash, 16)
                ).bit_count()
                ahash_distance = None
                if expected_ahash is not None:
                    observed_ahash = self._ahash(image)
                    ahash_distance = (
                        int(observed_ahash, 16) ^ int(expected_ahash, 16)
                    ).bit_count()
                if distance <= max_distance and (
                    ahash_distance is None or ahash_distance <= max_ahash_distance
                ):
                    output = self.capture_dir / f"{checkpoint}.png"
                    candidate_path.replace(output)
                    keep = True
                    digest = hashlib.sha256(output.read_bytes()).hexdigest()
                    self.checkpoints[checkpoint] = output
                    return digest, distance, ahash_distance
            finally:
                if not keep:
                    candidate_path.unlink(missing_ok=True)
            time.sleep(0.1)
        return None

    def observe_visual_activity(
        self,
        duration_ms: int,
        sample_interval_ms: int,
        min_changed_milli: int,
        min_active_samples: int,
    ) -> dict[str, int]:
        from PIL import ImageChops

        def sample():
            with tempfile.NamedTemporaryFile(
                suffix=".png", dir=self.capture_dir, delete=False
            ) as temp:
                candidate_path = Path(temp.name)
            try:
                if self._window() is None:
                    raise InteractionExecutionError("Limen window disappeared")
                self._capture_exact_window(candidate_path)
                return self._guest_visual_image(candidate_path).resize((64, 64))
            finally:
                candidate_path.unlink(missing_ok=True)

        baseline = sample()
        started = time.monotonic()
        deadline = started + duration_ms / 1000.0
        samples = 0
        active_samples = 0
        max_changed_milli = 0
        while time.monotonic() < deadline:
            remaining = deadline - time.monotonic()
            if remaining > 0:
                time.sleep(min(sample_interval_ms / 1000.0, remaining))
            candidate = sample()
            difference = ImageChops.difference(baseline, candidate)
            changed = sum(1 for value in difference.getdata() if value >= 12)
            changed_milli = changed * 1000 // (64 * 64)
            samples += 1
            if changed_milli >= min_changed_milli:
                active_samples += 1
            max_changed_milli = max(max_changed_milli, changed_milli)
            baseline = candidate

        observed_ms = int((time.monotonic() - started) * 1000)
        if active_samples < min_active_samples:
            raise InteractionExecutionError(
                "sustained visual activity did not meet the required sample count "
                f"({active_samples} < {min_active_samples})"
            )
        return {
            "duration_ms": duration_ms,
            "observed_ms": observed_ms,
            "samples": samples,
            "active_samples": active_samples,
            "max_changed_milli": max_changed_milli,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--script", type=Path, required=True)
    parser.add_argument("--pid", type=int, required=True)
    parser.add_argument("--trace", type=Path, required=True)
    parser.add_argument("--capture-dir", type=Path, required=True)
    args = parser.parse_args()
    if args.pid <= 0:
        parser.error("--pid must be positive")
    try:
        script = load_script(args.script)
        summary = execute_script(
            script,
            MacOSInteractionBackend(args.pid, args.capture_dir),
            JsonlRecorder(args.trace),
        )
    except (InteractionScriptError, InteractionExecutionError) as error:
        print(f"interaction failed: {error}", flush=True)
        return 2
    print(json.dumps(summary.__dict__, sort_keys=True, separators=(",", ":")), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
