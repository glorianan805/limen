#!/usr/bin/env python3
"""Limen summary receiver and developer aggregate dashboard (not deployed).

Bind to loopback behind an explicitly configured HTTPS reverse proxy. This
service never stores client IPs, user agents, cookies, logs, or installation IDs.
Raw retention must be chosen explicitly at startup. Aggregate publishing is off.
"""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hmac
import html
import json
import os
from pathlib import Path
import sqlite3
import threading
import time

MAX_BODY = 1024 * 1024
OUTCOMES = {'clean-exit', 'game-crash', 'launch-failure', 'hang', 'renderer-failure',
            'compile-worker-crash', 'out-of-memory', 'vm-failure', 'interrupted'}
ROUTES = {'dxmt', 'dxvk-kosmickrisp', 'dxvk-moltenvk', 'vkd3d-proton-kosmickrisp',
          'vkd3d-proton-moltenvk', 'wine-vkd3d-kosmickrisp', 'wine-vkd3d-moltenvk',
          'venus-kosmickrisp', 'venus-moltenvk', 'wined3d-gl',
          'wined3d-zink-kosmickrisp', 'wined3d-zink-moltenvk',
          'opengl-zink-kosmickrisp', 'opengl-zink-moltenvk', 'opengl-virgl',
          'virgl-cgl', 'llvmpipe', 'lavapipe', 'composed'}
EVENT_FIELDS = {'schema_version', 'event_id', 'steam_app_id', 'duration_seconds',
                'outcome', 'outcomes', 'app_version', 'runtime_version',
                'requested_route', 'actual_route', 'lean', 'graphics_pipeline_library',
                'windows_exception', 'performance'}
PERFORMANCE_FIELDS = {'game_frame_times', 'present_to_display', 'frames_presented',
                      'frames_shown', 'time_to_first_frame_ms', 'pipeline_creations',
                      'compile_conversion', 'compile_metal_build', 'pipeline_cache_hits',
                      'pipeline_cache_misses', 'msl_fallbacks', 'frame_time_source',
                      'present_call_durations', 'present_calls', 'present_successes', 'present_errors'}
TIMING_FIELDS = {'samples', 'total_us', 'p50_us', 'p95_us', 'p99_us', 'maximum_us',
                 'one_percent_low_fps', 'point_one_percent_low_fps', 'hitch_count'}


def integer(value, low=0, high=2**63 - 1):
    return type(value) is int and low <= value <= high


def version(value):
    return value is None or (isinstance(value, str) and 0 < len(value) <= 96
                             and all(c.isascii() and (c.isalnum() or c in '.-_+') for c in value))


def validate_timing(value):
    if value is None:
        return
    if not isinstance(value, dict) or set(value) != TIMING_FIELDS:
        raise ValueError('unknown timing fields')
    for key, number in value.items():
        if key.endswith('_fps'):
            if type(number) not in (int, float) or not 0 <= number <= 1_000_000:
                raise ValueError('invalid rate')
        elif not integer(number):
            raise ValueError('invalid timing')
    if not value['p50_us'] <= value['p95_us'] <= value['p99_us'] <= value['maximum_us']:
        raise ValueError('unordered timing quantiles')
    if value['hitch_count'] > value['samples']:
        raise ValueError('invalid hitch count')


def validate_event(event):
    if not isinstance(event, dict) or set(event) != EVENT_FIELDS:
        raise ValueError('unknown event fields')
    event_id = event['event_id']
    if (not integer(event['schema_version'], 1, 1) or not isinstance(event_id, str)
            or not 32 <= len(event_id) <= 64 or any(c not in '0123456789abcdefABCDEF' for c in event_id)):
        raise ValueError('invalid schema or event ID')
    if not integer(event['steam_app_id'], 1, 0xffffffff) or event['steam_app_id'] == 480:
        raise ValueError('invalid title')
    if not integer(event['duration_seconds'], 0, 31 * 24 * 3600):
        raise ValueError('invalid duration')
    if (event['outcome'] not in OUTCOMES or not isinstance(event['outcomes'], list)
            or not 1 <= len(event['outcomes']) <= len(OUTCOMES)
            or any(not isinstance(outcome, str) for outcome in event['outcomes'])
             or len(set(event['outcomes'])) != len(event['outcomes'])
            or any(outcome not in OUTCOMES for outcome in event['outcomes'])
            or event['outcomes'][0] != event['outcome']):
        raise ValueError('invalid outcome')
    for key in ('app_version', 'runtime_version'):
        if not version(event[key]):
            raise ValueError('invalid version')
    for key in ('requested_route', 'actual_route'):
        if event[key] is not None and event[key] not in ROUTES:
            raise ValueError('invalid route')
    for key in ('lean', 'graphics_pipeline_library'):
        if event[key] is not None and type(event[key]) is not bool:
            raise ValueError('invalid feature flag')
    exception = event['windows_exception']
    if exception is not None and (not isinstance(exception, str) or len(exception) != 8
                                  or any(c not in '0123456789abcdefABCDEF' for c in exception)):
        raise ValueError('invalid exception code')
    performance = event['performance']
    if not isinstance(performance, dict) or set(performance) != PERFORMANCE_FIELDS:
        raise ValueError('unknown performance fields')
    for key, value in performance.items():
        if key == 'frame_time_source':
            if value not in (None, 'venus-queue-present-call', 'neptune-wsi-present-call', 'game-present'):
                raise ValueError('invalid timing source')
        elif key in {'game_frame_times', 'present_to_display', 'compile_conversion', 'compile_metal_build', 'present_call_durations'}:
            validate_timing(value)
        elif value is not None and not integer(value):
            raise ValueError('invalid counter')


class EventStore:
    def __init__(self, path, retention_days, clock=time.time):
        if not 7 <= retention_days <= 3650:
            raise ValueError('choose raw retention from 7 to 3650 days (at least the client retry window)')
        self.path = Path(path)
        self.path.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        if self.path.is_symlink():
            raise ValueError('database must not be a symlink')
        self.retention_seconds = retention_days * 86400
        self.clock = clock
        self.lock = threading.Lock()
        with self.connect() as connection:
            connection.executescript("""
                CREATE TABLE IF NOT EXISTS events (
                    event_id TEXT PRIMARY KEY, received INTEGER NOT NULL, payload TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS aggregates (
                    group_key TEXT PRIMARY KEY, payload TEXT NOT NULL
                );
            """)
        os.chmod(self.path, 0o600)

    @contextmanager
    def connect(self):
        connection = sqlite3.connect(self.path, timeout=5)
        try:
            with connection:
                yield connection
        finally:
            connection.close()

    def receive(self, events):
        if not isinstance(events, list) or not 1 <= len(events) <= 32:
            raise ValueError('expected 1 to 32 events')
        for event in events:
            validate_event(event)
        accepted = 0
        with self.lock, self.connect() as connection:
            for event in events:
                changed = connection.execute('INSERT OR IGNORE INTO events VALUES (?, ?, ?)',
                    (event['event_id'], int(self.clock()), json.dumps(event, separators=(',', ':')))).rowcount
                if not changed:
                    continue
                accepted += 1
                group = {key: event[key] for key in ('steam_app_id', 'app_version', 'runtime_version',
                                                    'requested_route', 'actual_route', 'lean',
                                                    'graphics_pipeline_library')}
                group['frame_time_source'] = event['performance']['frame_time_source']
                key = json.dumps(group, sort_keys=True, separators=(',', ':'))
                previous = connection.execute('SELECT payload FROM aggregates WHERE group_key=?', (key,)).fetchone()
                aggregate = json.loads(previous[0]) if previous else dict(group, sessions=0, outcomes={}, frame_medians={})
                aggregate['sessions'] += 1
                for outcome in event['outcomes']:
                    aggregate['outcomes'][outcome] = aggregate['outcomes'].get(outcome, 0) + 1
                frames = event['performance']['game_frame_times']
                if frames and frames['samples'] >= 100:
                    # Fixed millisecond bins of session medians; no retained raw
                    # timestamps or user/session IDs are needed for aggregates.
                    bucket = str(min(10000, frames['p50_us'] // 1000))
                    aggregate['frame_medians'][bucket] = aggregate['frame_medians'].get(bucket, 0) + 1
                connection.execute('INSERT OR REPLACE INTO aggregates VALUES (?, ?)',
                    (key, json.dumps(aggregate, sort_keys=True)))
            connection.execute('DELETE FROM events WHERE received < ?', (int(self.clock()) - self.retention_seconds,))
        return accepted

    def aggregates(self):
        with self.lock, self.connect() as connection:
            connection.execute('DELETE FROM events WHERE received < ?', (int(self.clock()) - self.retention_seconds,))
            rows = [json.loads(row[0]) for row in connection.execute('SELECT payload FROM aggregates ORDER BY group_key')]
        for row in rows:
            counts = row.pop('frame_medians')
            samples = sum(counts.values())
            row['measured_sessions'] = samples
            row['median_session_frame_us'] = None
            if samples:
                cumulative = 0
                for bucket, count in sorted(counts.items(), key=lambda pair: int(pair[0])):
                    cumulative += count
                    if cumulative >= (samples + 1) // 2:
                        row['median_session_frame_us'] = int(bucket) * 1000 + 500
                        break
        return rows


def handler_type(store, admin_token, public_aggregates=False):
    class Handler(BaseHTTPRequestHandler):
        server_version = 'LimenTelemetry/1'
        def setup(self):
            super().setup()
            self.connection.settimeout(10)
        def log_message(self, _format, *_args):
            pass  # Never persist source IPs, user-agent strings or request paths.
        def reply(self, status, value, content_type='application/json'):
            data = value.encode() if isinstance(value, str) else json.dumps(value, allow_nan=False).encode()
            self.send_response(status)
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.send_header('Content-Security-Policy', "default-src 'none'; style-src 'unsafe-inline'")
            self.end_headers()
            self.wfile.write(data)
        def authorized(self):
            supplied = self.headers.get('Authorization', '')
            return bool(admin_token) and hmac.compare_digest(supplied.encode('utf-8'), ('Bearer ' + admin_token).encode('utf-8'))
        def do_POST(self):
            if self.path != '/v1/events':
                return self.reply(404, {'error': 'not found'})
            if self.headers.get('Content-Type', '').split(';')[0] != 'application/json':
                return self.reply(415, {'error': 'JSON required'})
            if self.headers.get('Transfer-Encoding'):
                return self.reply(400, {'error': 'content length required'})
            try:
                length = int(self.headers.get('Content-Length', '-1'))
                if not 0 < length <= MAX_BODY:
                    return self.reply(413, {'error': 'invalid batch size'})
                self.connection.settimeout(10)
                raw = self.rfile.read(length)
                if len(raw) != length:
                    return self.reply(400, {'error': 'incomplete body'})
                body = json.loads(raw, parse_constant=lambda value: (_ for _ in ()).throw(ValueError(value)))
                if not isinstance(body, dict) or set(body) != {'schema_version', 'events'} or body['schema_version'] != 1:
                    raise ValueError('unsupported batch')
                accepted = store.receive(body['events'])
                self.reply(200, {'accepted': accepted})
            except (ValueError, TypeError, KeyError):
                self.reply(400, {'error': 'invalid summary schema'})
            except (OSError, sqlite3.Error):
                self.reply(503, {'error': 'temporarily unavailable'})
        def do_GET(self):
            if self.path == '/health':
                return self.reply(200, {'schema_version': 1})
            if self.path not in ('/v1/aggregates', '/dashboard'):
                return self.reply(404, {'error': 'not found'})
            if not public_aggregates and not self.authorized():
                return self.reply(401, {'error': 'developer authorization required'})
            rows = store.aggregates()
            if self.path == '/v1/aggregates':
                return self.reply(200, {'schema_version': 1, 'aggregates': rows})
            cells = []
            for row in rows:
                outcomes = row['outcomes']
                cells.append('<tr>' + ''.join('<td>' + html.escape(str(value)) + '</td>' for value in (
                    row['steam_app_id'], row['actual_route'] or 'unobserved',
                    row['requested_route'] or 'unknown', row['runtime_version'] or 'unknown',
                    row['sessions'], outcomes.get('clean-exit', 0), outcomes.get('game-crash', 0),
                    outcomes.get('hang', 0), row['frame_time_source'] or 'unavailable', row['measured_sessions'],
                    row['median_session_frame_us'] if row['median_session_frame_us'] is not None else 'unavailable',
                )) + '</tr>')
            page = """<!doctype html><html lang="en"><meta charset="utf-8"><title>Limen telemetry</title>
                <style>body{font:15px system-ui;margin:2rem}table{border-collapse:collapse}td,th{border:1px solid #bbb;padding:.5rem;text-align:left}</style>
                <h1>Limen session aggregates</h1><p>Anonymous, consented reports. Missing measurements are unavailable.
                Session outcomes may overlap. A clean exit does not prove correct rendering. Frame values are the median of session medians,
                rounded to 1 ms. Venus queue-present values measure API calls, not display/scanout timing.
                 No individual sessions or identifiers are displayed.</p>
                <table><thead><tr><th>Steam app</th><th>Observed route</th><th>Requested route</th><th>Runtime</th>
                <th>Sessions</th><th>Clean exits</th><th>Crashes</th><th>Hangs</th><th>Timing source</th><th>Measured sessions</th>
                <th>Median frame µs</th></tr></thead><tbody>""" + ''.join(cells) + '</tbody></table></html>'
            self.reply(200, page, 'text/html; charset=utf-8')
    return Handler


class SummaryServer(ThreadingHTTPServer):
    """Bound concurrent request memory and suppress the default IP error log."""
    daemon_threads = True
    def __init__(self, address, handler):
        self.slots = threading.BoundedSemaphore(32)
        super().__init__(address, handler)
    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self.slots.release()
            raise
    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()
    def handle_error(self, request, client_address):
        # BaseServer's default traceback prints the remote address. Do not keep
        # it in a service-manager log; clients retain unsent events for retry.
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--database', type=Path, required=True)
    parser.add_argument('--retention-days', type=int, required=True,
                        help='User-approved raw-event retention; aggregates persist')
    parser.add_argument('--port', type=int, default=8768)
    parser.add_argument('--public-aggregates', action='store_true',
                        help='Enable only after the project owner chooses public aggregates')
    args = parser.parse_args()
    token = os.environ.get('LIMEN_TELEMETRY_ADMIN_TOKEN', '')
    if not args.public_aggregates and len(token) < 32:
        parser.error('set a private LIMEN_TELEMETRY_ADMIN_TOKEN of at least 32 characters')
    store = EventStore(args.database, args.retention_days)
    server = SummaryServer(('127.0.0.1', args.port), handler_type(store, token, args.public_aggregates))
    server.daemon_threads = True
    print('Limen telemetry listening on loopback; HTTPS proxy and deployment approval are required.', flush=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
