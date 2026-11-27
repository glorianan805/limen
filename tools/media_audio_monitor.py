"""Measure only the isolated guest/container test tone; retain no PCM."""
from array import array
import json
import math
import os
from pathlib import Path
import resource
import subprocess
import threading
import time


def desktop_scheduling(env, proc=Path('/proc')):
    """Inspect the connected server, never the SSH probe's unrelated limits."""
    objects = json.loads(subprocess.check_output(['pw-dump'], env=env, text=True, timeout=10))
    core, = [item for item in objects if item.get('type') == 'PipeWire:Interface:Core']
    pid = int(core['info']['props']['application.process.id'])
    if (proc / str(pid) / 'comm').read_text().strip() != 'pipewire':
        raise ValueError('the connected audio server is not PipeWire')
    limits = resource.prlimit(pid, resource.RLIMIT_RTPRIO)
    loops = []
    for task in (proc / str(pid) / 'task').iterdir():
        if task.joinpath('comm').read_text().strip().startswith('data-loop'):
            tid = int(task.name)
            loops.append(dict(tid=tid, policy=os.sched_getscheduler(tid),
                              priority=os.sched_getparam(tid).sched_priority))
    passed = limits == (88, 88) and bool(loops) and all(
        row['policy'] & ~os.SCHED_RESET_ON_FORK == os.SCHED_FIFO and row['priority'] == 88
        for row in loops)
    return dict(pid=pid, realtime_limit=limits, data_loops=loops, passed=passed)


class Signal:
    rate = 44100

    def __init__(self):
        self.frames = self.tone_frames = self.peak = 0
        self.max_rms = 0.0

    def feed(self, data):
        values = array('h'); values.frombytes(data[:len(data) // 2 * 2])
        if not values:
            return
        self.frames += len(values)
        peak = max(abs(v) for v in values)
        rms = math.sqrt(sum(v * v for v in values) / len(values))
        crossings = sum((a < 0) != (b < 0) for a, b in zip(values, values[1:]))
        hz = crossings * self.rate / (2 * len(values))
        self.peak = max(self.peak, peak); self.max_rms = max(self.max_rms, rms)
        if peak >= 32 and rms >= 8 and 850 <= hz <= 1150:
            self.tone_frames += len(values)

    def report(self):
        seconds = self.tone_frames / self.rate
        return dict(rate=self.rate, channels=1, frames=self.frames, peak=self.peak,
                    max_rms=self.max_rms, tone_seconds=seconds, passed=seconds > 1.5)


class Monitor:
    def __init__(self, env):
        self.env = env
        self.signal = Signal()

    def __enter__(self):
        self.sink = subprocess.check_output(['pactl', 'get-default-sink'], env=self.env, text=True).strip()
        self.child = subprocess.Popen(['parec', '--device=' + self.sink + '.monitor',
            '--format=s16le', '--rate=44100', '--channels=1', '--latency-msec=20',
            '--client-name=Limen-media-check'], env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

        def receive():
            while data := self.child.stdout.read(4096):
                self.signal.feed(data)
        self.thread = threading.Thread(target=receive, daemon=True); self.thread.start()
        # Wait for the capture stream to connect before starting the player.
        # Silence isn't expected to produce data while a sink is suspended.
        try:
            for unused in range(50):
                if self.child.poll() is not None:
                    raise RuntimeError('VM audio monitor exited before playback')
                outputs = json.loads(subprocess.check_output(
                    ['pactl', '--format=json', 'list', 'source-outputs'], env=self.env, text=True))
                if any(str(item.get('properties', {}).get('application.process.id')) == str(self.child.pid)
                       for item in outputs):
                    break
                time.sleep(.02)
            else:
                raise RuntimeError('VM audio monitor did not connect')
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *unused):
        if self.child.poll() is None:
            self.child.terminate()
        self.child.wait(timeout=5); self.thread.join(timeout=5)
        self.error = self.child.stderr.read().decode(errors='replace')
        self.child.stdout.close(); self.child.stderr.close()

    def report(self):
        result = self.signal.report()
        result['passed'] &= self.child.returncode in (0, -15) and not self.thread.is_alive()
        return dict(result, source=self.sink + '.monitor', monitor_error=self.error,
                    scope='guest/container sink monitor, generated tone only; no PCM retained')
