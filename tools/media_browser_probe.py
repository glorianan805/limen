#!/usr/bin/env python3
"""Run the same local browser fixture page headlessly or on the guest desktop.

No WebDriver, remote browser account, downloaded extension or CDM. Profiles
are disposable, and loader traces belong to this exact browser process tree.
"""
import argparse
import functools
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from urllib.parse import urlsplit
from media_progress import progress


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser", choices=("chromium", "firefox", "cef"))
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--display", action="store_true")
    parser.add_argument("--only", choices=('mse', 'webaudio', 'webrtc', 'webcodecs', 'audio_webcodecs'))
    parser.add_argument("--verbose", action='store_true')
    parser.add_argument("--skip", default='', help="comma-separated WebCodecs audio families not to run")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    completed = threading.Event()

    class Handler(SimpleHTTPRequestHandler):
        def log_message(self, *unused):
            pass

        def do_GET(self):
            if urlsplit(self.path).path == "/probe.html":
                data = Path(__file__).with_suffix('.html').read_bytes()
                self.send_response(200)
                self.send_header('Content-Type', 'text/html; charset=utf-8')
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            else:
                super().do_GET()

        def do_POST(self):
            if self.path not in ('/result', '/progress'):
                self.send_error(404)
                return
            size = int(self.headers.get('Content-Length', '0'))
            if not 0 < size < 2 * 1024 * 1024:
                self.send_error(413)
                return
            value = json.loads(self.rfile.read(size))
            if self.path == '/progress':
                progress(value.get('stage', 'unknown'))
            (args.output / ('results.json' if self.path == '/result' else 'progress.json')).write_text(json.dumps(value, indent=2) + '\n')
            self.send_response(204)
            self.end_headers()
            if self.path == '/result':
                completed.set()

    server = ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Handler, directory=str(args.fixtures)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    host, port = server.server_address
    url = f'http://{host}:{port}/probe.html'
    query = [k + '=' + v for k, v in (('only', args.only), ('skip', args.skip)) if v]
    if query:
        url += '?' + '&'.join(query)
    with tempfile.TemporaryDirectory(prefix='limen-media-profile-') as directory:
        if args.browser in ('chromium', 'cef'):
            cmd = [args.binary, '--user-data-dir=' + directory, '--no-first-run',
                   '--disable-background-networking', '--no-default-browser-check',
                   '--autoplay-policy=no-user-gesture-required']
            if args.verbose:
                cmd += ['--enable-logging=stderr', '--vmodule=*demuxer*=2,*webm*=2,*video_decoder*=2']
            if args.browser == 'cef':
                # Match the selected Steam launcher, rather than qualifying a
                # separate accelerated CEF path that Steam disables by default.
                cmd += ['--cache-path=' + directory, '--enable-chrome-runtime',
                        '--disable-gpu', '--disable-gpu-compositing']
            elif not args.display:
                cmd += ['--headless']
        else:
            Path(directory, 'user.js').write_text(
                'user_pref("media.autoplay.default", 0);\n'
                'user_pref("media.autoplay.block-webaudio", false);\n'
                'user_pref("media.gmp-widevinecdm.enabled", false);\n'
                'user_pref("media.gmp-manager.updateEnabled", false);\n'
                'user_pref("extensions.update.enabled", false);\n'
                'user_pref("app.update.auto", false);\n')
            cmd = [args.binary, '--no-remote', '--profile', directory]
            if not args.display:
                cmd += ['--headless']
        cmd.append('--url=' + url if args.browser == 'cef' else url)
        env = dict(os.environ, LD_DEBUG='libs,versions', LD_DEBUG_OUTPUT=str(args.output.resolve() / 'loader'))
        with (args.output / 'browser.log').open('w') as log:
            child = subprocess.Popen(cmd, env=env, stdout=log, stderr=log)
            try:
                for unused in range(300):
                    if completed.wait(1):
                        break
                    if child.poll() is not None:
                        raise RuntimeError('browser exited before returning the local media matrix')
                else:
                    raise RuntimeError('browser did not return the local media matrix')
            finally:
                child.terminate()
                child.wait(timeout=30)
                server.shutdown()


if __name__ == '__main__':
    main()
