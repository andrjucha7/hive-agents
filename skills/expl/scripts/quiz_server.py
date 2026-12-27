#!/usr/bin/env python3
"""Local quiz server for /expl. Stdlib only.

Serves <root>/quizzes/ and accepts POST /submit/<lesson-id>, writing
<root>/answers/<lesson-id>.json. Binds to 127.0.0.1 only. Dotfiles/dirs
(e.g. .keys/) are never served.

Usage:
  quiz_server.py start  --root <project>/.expl [--port 8765]
  quiz_server.py stop   --root <project>/.expl
  quiz_server.py status --root <project>/.expl
  quiz_server.py serve  --root ... --port ...   (internal: foreground)
"""
import argparse
import datetime
import http.server
import json
import os
import re
import signal
import socket
import subprocess
import sys
import time
import urllib.request

ID_RE = re.compile(r"^[0-9]{2,3}-[a-z0-9-]{1,80}$")
MAX_BODY = 1_000_000


def state_path(root):
    return os.path.join(root, "server.json")


def read_state(root):
    try:
        with open(state_path(root)) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def alive(state):
    if not state:
        return False
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{state['port']}/__expl_ping", timeout=1) as r:
            return r.read().decode() == os.path.abspath(state["root"])
    except Exception:
        return False


def free_port(preferred):
    for port in [preferred] + list(range(preferred + 1, preferred + 50)):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    raise SystemExit("no free port found")


def make_handler(root):
    root = os.path.abspath(root)

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=root, **kw)

        def log_message(self, *a):
            pass

        def do_GET(self):
            if self.path == "/__expl_ping":
                body = root.encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            path = self.path.split("?", 1)[0]
            parts = [p for p in path.split("/") if p]
            # Only quizzes/ and lessons/ are public; never dotfiles, keys, answers.
            if not parts or parts[0] not in ("quizzes", "lessons") or any(p.startswith(".") or ".." in p for p in parts):
                self.send_error(404)
                return
            super().do_GET()

        def do_POST(self):
            m = re.match(r"^/submit/([^/?]+)$", self.path)
            if not m or not ID_RE.match(m.group(1)):
                self.send_error(404)
                return
            # Reject cross-site posts: only accept from our own origin.
            origin = self.headers.get("Origin")
            host = self.headers.get("Host", "")
            if origin and origin not in (f"http://{host}",):
                self.send_error(403)
                return
            length = int(self.headers.get("Content-Length") or 0)
            if length <= 0 or length > MAX_BODY:
                self.send_error(400)
                return
            try:
                data = json.loads(self.rfile.read(length))
                answers = data["answers"]
                assert isinstance(answers, dict)
            except Exception:
                self.send_error(400)
                return
            lesson_id = m.group(1)
            out = {
                "id": lesson_id,
                "submitted_at": datetime.datetime.now().isoformat(timespec="seconds"),
                "answers": answers,
            }
            os.makedirs(os.path.join(root, "answers"), exist_ok=True)
            with open(os.path.join(root, "answers", lesson_id + ".json"), "w") as f:
                json.dump(out, f, indent=2, ensure_ascii=False)
            body = b'{"ok":true}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return Handler


def cmd_serve(root, port):
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", port), make_handler(root))
    httpd.serve_forever()


def cmd_start(root, port):
    root = os.path.abspath(root)
    state = read_state(root)
    if alive(state):
        print(f"http://127.0.0.1:{state['port']}")
        return
    os.makedirs(os.path.join(root, "quizzes"), exist_ok=True)
    port = free_port(port)
    log = open(os.path.join(root, "server.log"), "a")
    proc = subprocess.Popen(
        [sys.executable, os.path.abspath(__file__), "serve", "--root", root, "--port", str(port)],
        stdout=log, stderr=log, stdin=subprocess.DEVNULL, start_new_session=True,
    )
    state = {"port": port, "pid": proc.pid, "root": root}
    for _ in range(30):
        if alive(state):
            break
        time.sleep(0.1)
    else:
        raise SystemExit("server failed to start; see " + os.path.join(root, "server.log"))
    with open(state_path(root), "w") as f:
        json.dump(state, f)
    print(f"http://127.0.0.1:{port}")


def cmd_stop(root):
    state = read_state(root)
    if state and alive(state):
        try:
            os.kill(state["pid"], signal.SIGTERM)
        except OSError:
            pass
    try:
        os.remove(state_path(root))
    except OSError:
        pass
    print("stopped")


def cmd_status(root):
    state = read_state(root)
    print(f"running http://127.0.0.1:{state['port']}" if alive(state) else "not running")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["start", "stop", "status", "serve"])
    ap.add_argument("--root", required=True, help="path to the project's .expl directory")
    ap.add_argument("--port", type=int, default=8765)
    a = ap.parse_args()
    {"start": lambda: cmd_start(a.root, a.port), "stop": lambda: cmd_stop(a.root),
     "status": lambda: cmd_status(a.root), "serve": lambda: cmd_serve(a.root, a.port)}[a.cmd]()


if __name__ == "__main__":
    main()
