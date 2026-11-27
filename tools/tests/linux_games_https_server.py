"""Private-CA HTTPS fixture for the real Linux Games installer (no keychain)."""
import argparse
import json
from pathlib import Path
import socket
import ssl
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def serve(root, payload):
    def openssl(*args):
        subprocess.run(['openssl', *args], cwd=root, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
            '-subj', '/CN=Limen test CA', '-keyout', 'ca.key', '-out', 'ca.pem')
    openssl('req', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=localhost',
            '-keyout', 'server.key', '-out', 'server.csr')
    (root / 'extensions').write_text('subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n')
    openssl('x509', '-req', '-in', 'server.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key',
            '-CAcreateserial', '-days', '1', '-extfile', 'extensions', '-out', 'server.pem')
    data = payload.read_bytes()
    dropped = set()
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            mode = self.path.strip('/').split('/')[-1]
            with lock, (root / 'requests.jsonl').open('a') as log:
                log.write(json.dumps({'path': self.path, 'range': self.headers.get('Range'),
                                      'host': self.headers.get('Host')}) + '\n')
            if self.path.startswith('/redirect/') or mode == 'downgrade':
                self.send_response(302)
                protocol = 'http' if mode == 'downgrade' else 'https'
                port = target.server_port
                self.send_header('Location', f'{protocol}://localhost:{port}/{mode}')
                self.end_headers()
                return
            if mode == '416':
                self.send_response(416)
                self.send_header('Content-Range', f'bytes */{len(data)}')
                self.end_headers()
                return
            start = 0
            if self.headers.get('Range') and mode != 'ignore':
                start = int(self.headers['Range'].split('=')[1].split('-')[0])
            body = data if mode != 'wrong' else bytes(b ^ 1 for b in data)
            if mode == 'short':
                body = body[:-512]
            self.send_response(206 if start else 200)
            self.send_header('Content-Length', str(len(body) - start))
            if start:
                self.send_header('Content-Range', f'bytes {start}-{len(body)-1}/{len(body)}')
            self.end_headers()
            with lock:
                drop = mode == 'drop' and mode not in dropped
                dropped.add(mode)
            end = len(body) // 2 if drop else len(body)
            try:
                for offset in range(start, end, 16384):
                    self.wfile.write(body[offset:min(offset + 16384, end)])
                    self.wfile.flush()
                    if mode == 'slow':
                        time.sleep(.03)
                if drop:
                    self.connection.shutdown(socket.SHUT_RDWR)
            except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
                pass

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(root / 'server.pem', root / 'server.key')
    target = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    origin = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    for server in (target, origin):
        server.socket = context.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
    # The client waits for existence, so publish only the complete JSON.
    ready = root / 'ready.json.tmp'
    ready.write_text(json.dumps({'url': f'https://{origin.server_address[0]}:{origin.server_port}'}))
    ready.replace(root / 'ready.json')
    threading.Event().wait()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('payload', type=Path)
    args = parser.parse_args()
    serve(args.root, args.payload)
