#!/bin/sh
# Developer-only observer for an explicitly isolated disposable guest. It makes
# no display/window changes and records only dock/panel geometry, not user titles.
exec python3 -u - <<'PY'
import json
from pathlib import Path
import re
import subprocess
import time


def run(*args):
    p = subprocess.run(args, text=True, capture_output=True, timeout=2, check=False)
    if p.returncode:
        return ""
    return p.stdout


output = Path.home() / "Shared/limen-geometry-qa.jsonl"
output.parent.mkdir(parents=True, exist_ok=True)
last = None
started = time.monotonic()
with output.open("a", buffering=1) as log:
    while time.monotonic() - started < 600:
        query = run("xrandr", "--current")
        dimensions = re.search(r"current (\d+) x (\d+)", query)
        root = list(map(int, dimensions.groups())) if dimensions else None
        workarea = run("xprop", "-root", "_NET_WORKAREA").strip()
        windows = []
        for line in run("wmctrl", "-lpGx").splitlines():
            fields = line.split(None, 9)
            if len(fields) < 9 or fields[7].lower() not in ("plank.plank", "tint2.tint2", "xterm.xterm", "limen-terminal.limenterminal"):
                continue
            try:
                item = {"id": fields[0], "pid": int(fields[2]), "rect": list(map(int, fields[3:7])), "class": fields[7]}
            except ValueError:
                continue
            if fields[7].lower() == "plank.plank":
                item["strut"] = run("xprop", "-id", fields[0], "_NET_WM_STRUT_PARTIAL").strip()
            windows.append(item)
        state = {"root": root, "workarea": workarea, "windows": windows}
        if state != last:
            row = {"seconds": round(time.monotonic() - started, 3), **state}
            encoded = json.dumps(row, sort_keys=True)
            log.write(encoded + "\n")
            print(encoded)
            last = state
        time.sleep(0.5)
PY
