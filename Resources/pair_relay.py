#!/usr/bin/env python3
"""Network front end for click-to-connect pairing and live speed. Standard library only.

The widget is ad-hoc signed, so the macOS firewall would stop it listening; the
engine's own Python is signed by its developer and may. This script only moves
bytes: all protocol state and crypto stay in the widget.

  pair_relay.py [port]

stdout: {"ready": port} once listening, then one line per request
        {"n": 1, "ip": "...", "path": "/pair/...", "body": {...}}
stdin:  {"n": 1, "status": 200, "body": {...}}
It exits when stdin closes, so it cannot outlive the widget.
"""
import http.server
import json
import os
import socket
import socketserver
import sys
import threading

PORT = 47113
PATHS = {"/pair/" + p for p in ("hello", "start", "reveal", "poll", "cancel")} | {"/live"}
MAX_BODY = 4096
MAX_CONNECTIONS = 8
TIMEOUT = 5          # each socket read or write, and the widget's answer
DEADLINE = 12        # a whole connection, however slowly it trickles

lock = threading.Lock()
waiting = {}         # n -> [Event, reply or None]
count = 0


def ask(ip, path, body):
    """Hand one request to the widget and wait for its answer."""
    global count
    slot = [threading.Event(), None]
    with lock:
        count += 1
        n = count
        waiting[n] = slot
        sys.stdout.write(json.dumps({"n": n, "ip": ip, "path": path, "body": body}) + "\n")
        sys.stdout.flush()
    slot[0].wait(TIMEOUT)
    with lock:
        del waiting[n]
    return slot[1]


class Handler(http.server.BaseHTTPRequestHandler):
    timeout = TIMEOUT

    def setup(self):
        super().setup()
        self.deadline = threading.Timer(DEADLINE, self.cut)
        self.deadline.daemon = True
        self.deadline.start()

    def cut(self):
        try:
            self.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

    def finish(self):
        self.deadline.cancel()
        try:
            super().finish()
        except OSError:
            pass

    def log_message(self, *args):
        pass

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)

    def refuse(self, status, why):
        self.reply(status, {"error": why})

    def send_error(self, code, message=None, explain=None):
        # http.server's own refusals, such as an unknown method
        self.refuse(405 if code == 501 else code, "bad request")

    def do_POST(self):
        length = self.headers.get("Content-Length", "")
        size = int(length) if length.isascii() and length.isdigit() else -1
        # read a refused body too (within reason), or the reply is lost to a reset
        raw = self.rfile.read(min(size, 16 * MAX_BODY)) if size > 0 else b""
        if self.path not in PATHS:
            return self.refuse(404, "not found")
        if "Origin" in self.headers:
            return self.refuse(403, "not from a web page")
        if self.headers.get_content_type() != "application/json":
            return self.refuse(415, "json only")
        if size < 0:
            return self.refuse(411, "length required")
        if size > MAX_BODY:
            return self.refuse(413, "too large")
        try:
            body = json.loads(raw)
        except (ValueError, RecursionError):
            body = None
        if not isinstance(body, dict):
            return self.refuse(400, "bad request")
        answer = ask(self.client_address[0], self.path, body)
        if answer is None:
            return self.refuse(504, "no answer")
        self.reply(answer["status"], answer["body"])

    def do_GET(self):
        self.refuse(405, "post only")

    do_HEAD = do_PUT = do_DELETE = do_OPTIONS = do_PATCH = do_GET


class Server(socketserver.ThreadingTCPServer):
    # not http.server.HTTPServer: it looks up this machine's name while binding
    allow_reuse_address = True
    daemon_threads = True
    request_queue_size = 32
    slots = threading.BoundedSemaphore(MAX_CONNECTIONS)

    def process_request(self, request, address):
        if not self.slots.acquire(blocking=False):
            return self.shutdown_request(request)
        super().process_request(request, address)

    def process_request_thread(self, request, address):
        try:
            super().process_request_thread(request, address)
        finally:
            self.slots.release()

    def handle_error(self, request, address):
        pass


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else PORT
    try:
        server = Server(("0.0.0.0", port), Handler)
    except OSError as e:
        print(json.dumps({"error": e.strerror or str(e)}), flush=True)
        sys.exit(1)
    print(json.dumps({"ready": port}), flush=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    for line in sys.stdin:
        try:
            answer = json.loads(line)
            with lock:
                slot = waiting.get(answer["n"])
            if slot:
                slot[1] = {"status": int(answer["status"]), "body": answer["body"]}
                slot[0].set()
        except (ValueError, KeyError, TypeError):
            pass
    os._exit(0)


if __name__ == "__main__":
    main()
