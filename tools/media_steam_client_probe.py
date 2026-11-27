#!/usr/bin/env python3
"""Qualify an already-running diagnostic Steam client, without login or restart.

Requires guest-loopback CEF debugging and LD_DEBUG=libs,versions at launch.
Only the public Dota 2 store target is navigated, then restored. The same
original fixture page runs after a real local diagnostic-button gesture.
Ordinary Steam launches aren't changed or given a debugging listener.
"""
import argparse
import functools
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import sys
import threading
import time
import urllib.request
from urllib.parse import urlsplit
from media_progress import progress

PUBLIC_TARGET = 'https://store.steampowered.com/app/570/'
# Guest loopback only; never a network host.
LOOPBACK, LOOPBACK_NAME = '127.0.0.1', 'localhost'


def local_debugger_url(url, port):
    parsed = urlsplit(url)
    if (parsed.scheme != 'ws' or parsed.hostname not in ('127.0.0.1', 'localhost', '::1')
            or parsed.port != port or parsed.username or parsed.password or parsed.query or parsed.fragment
            or not parsed.path.startswith('/devtools/page/')):
        raise ValueError('Steam CDP must be a guest-loopback page target')
    return url


class ChromiumProtocol:
    """The existing acceptance adapter, using a pinned local Python module."""
    def __init__(self, url, port):
        sys.path.insert(0, str(Path(__file__).resolve().parent / 'vendor'))
        import websocket
        self.socket = websocket.create_connection(local_debugger_url(url, port),
            origin=f'http://{LOOPBACK_NAME}:{port}', timeout=45,
            http_no_proxy=['127.0.0.1', 'localhost', '::1'])
        self.sequence = 0

    def command(self, method, params=None):
        self.sequence += 1
        self.socket.send(json.dumps(dict(id=self.sequence, method=method, params=params or {})))
        while True:
            response = json.loads(self.socket.recv())
            if response.get('id') == self.sequence:
                if 'error' in response:
                    raise RuntimeError(response['error'])
                return response.get('result', {})

    def evaluate(self, expression):
        result = self.command('Runtime.evaluate', dict(expression=expression, returnByValue=True))
        if result.get('exceptionDetails'):
            raise RuntimeError(result['exceptionDetails'])
        return result['result'].get('value')


def loader_proof(steam, proc=Path('/proc')):
    """Read actual loader initializations from the diagnostic client's env."""
    prefixes = set()
    expected_executable = (steam / 'steamrtarm64/steam').resolve()
    for process in proc.glob('[0-9]*'):
        try:
            if (process / 'comm').read_text().strip() != 'steam':
                continue
            executable = (process / 'exe').resolve(strict=True)
            if executable != expected_executable:
                continue
            env = dict(part.split(b'=', 1) for part in (process / 'environ').read_bytes().split(b'\0') if b'=' in part)
            if b'libs' not in env.get(b'LD_DEBUG', b'').split(b',') or not env.get(b'LD_DEBUG_OUTPUT'):
                continue
            prefix = Path(os.fsdecode(env[b'LD_DEBUG_OUTPUT']))
            if not prefix.is_absolute() or prefix.parent.is_symlink():
                raise ValueError('unsafe diagnostic loader trace directory')
            prefixes.add(prefix)
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
    if not prefixes:
        raise RuntimeError('Start the owned diagnostic Steam client with LD_DEBUG=libs,versions and LD_DEBUG_OUTPUT')
    loaded, total = set(), 0
    for prefix in prefixes:
        for trace in prefix.parent.glob(prefix.name + '.*'):
            if trace.is_symlink() or not trace.is_file():
                raise ValueError('unsafe diagnostic loader trace')
            total += trace.stat().st_size
            if total > 64 * 1024**2:
                raise ValueError('diagnostic Steam loader traces exceed the 64 MiB bound')
            for line in trace.read_text(errors='replace').splitlines():
                match = re.search(r'calling init:\s*(/\S+)', line)
                if match and Path(match[1]).name.startswith(('libcef.', 'libavcodec.', 'libavformat.', 'libavutil.', 'libpulse.')):
                    loaded.add(Path(match[1]))
    expected_cef = (steam / 'steamrtarm64/libcef.so').resolve()
    if expected_cef not in {path.resolve() for path in loaded}:
        raise RuntimeError('the real client has no loader initialization for its CEF library')
    proof = []
    for path in sorted(loaded):
        with path.open('rb') as library:
            digest = hashlib.file_digest(library, 'sha256').hexdigest()
        proof.append(dict(path=str(path), sha256=digest, bytes=path.stat().st_size,
                          proof='LD_DEBUG calling init'))
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fixtures', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--steam', type=Path, required=True)
    parser.add_argument('--port', type=int, default=8080)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        raise ValueError('invalid Steam CDP port')
    args.output.mkdir(parents=True, exist_ok=True)
    if (args.output / 'results.json').exists():
        raise ValueError('a stale real-client matrix cannot qualify a new run')
    targets = json.load(urllib.request.urlopen(f'http://{LOOPBACK}:{args.port}/json', timeout=10))
    selected = [target for target in targets if target.get('type') == 'page' and target.get('url', '').startswith(PUBLIC_TARGET)]
    if len(selected) != 1:
        raise RuntimeError('Open the public Dota 2 store page in the owned diagnostic Steam client')
    original = selected[0]['url']
    page = ChromiumProtocol(selected[0]['webSocketDebuggerUrl'], args.port)
    complete = threading.Event()

    class Handler(SimpleHTTPRequestHandler):
        def log_message(self, *unused):
            pass

        def do_GET(self):
            if urlsplit(self.path).path == '/probe.html':
                data = Path(__file__).with_name('media_browser_probe.html').read_bytes()
                self.send_response(200)
                self.send_header('Content-Type', 'text/html; charset=utf-8')
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            else:
                super().do_GET()

        def do_POST(self):
            if self.path not in ('/progress', '/result'):
                self.send_error(404)
                return
            size = int(self.headers.get('Content-Length', '0'))
            if not 0 < size < 2 * 1024**2:
                self.send_error(413)
                return
            data = json.loads(self.rfile.read(size))
            (args.output / ('results.json' if self.path == '/result' else 'progress.json')).write_text(json.dumps(data, indent=2) + '\n')
            if self.path == '/progress':
                progress(data.get('stage', 'unknown'))
            self.send_response(204)
            self.end_headers()
            if self.path == '/result':
                complete.set()

    server = ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Handler, directory=str(args.fixtures)))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        url = f'http://{LOOPBACK}:{server.server_port}/probe.html?defer=1'
        page.command('Page.navigate', dict(url=url))
        for unused in range(50):
            time.sleep(.1)
            try:
                box = page.evaluate("(()=>{const b=document.querySelector('#start-media-check');if(!b)return null;b.scrollIntoView({block:'center'});const r=b.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2,url:location.href}})()")
                if box and box['url'] == url:
                    break
            except RuntimeError:
                pass
        else:
            raise RuntimeError('the real Steam client did not open the local fixture page')
        for event in ('mouseMoved', 'mousePressed', 'mouseReleased'):
            page.command('Input.dispatchMouseEvent', dict(type=event, x=box['x'], y=box['y'], button='left', clickCount=1))
        if not complete.wait(300):
            raise RuntimeError('the real Steam client did not return its complete media matrix')
        data = json.loads((args.output / 'results.json').read_text())
        if 'Valve Steam Client' not in data.get('userAgent', ''):
            raise RuntimeError('the result is not from the real Steam application')
        proof = loader_proof(args.steam.resolve())
        (args.output / 'actual-loader-initializations.json').write_text(json.dumps(proof, indent=2) + '\n')
    finally:
        try:
            page.command('Page.navigate', dict(url=original))
        finally:
            page.socket.close()
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


if __name__ == '__main__':
    main()
