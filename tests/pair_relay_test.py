"""pair_relay.py over real loopback. Run by pairing.test.sh: <relay> <port>."""
import http.client
import json
import socket
import subprocess
import sys
import threading
import time

RELAY, PORT = sys.argv[1], int(sys.argv[2])
passed = failed = 0
seen = []


def check(what, ok, detail=""):
    global passed, failed
    if ok:
        passed += 1
        print("ok   - " + what)
    else:
        failed += 1
        print("FAIL - %s %s" % (what, detail))


def start(port=PORT):
    p = subprocess.Popen([sys.executable, "-I", "-B", RELAY, str(port)],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    return p, json.loads(p.stdout.readline())


def serve(p):
    """Stand in for the widget: echo the path back, except for "silent" bodies."""
    for line in p.stdout:
        m = json.loads(line)
        seen.append(m)
        if m["body"].get("silent"):
            continue
        p.stdin.write(json.dumps({"n": m["n"], "status": 201 if m["body"] else 200,
                                  "body": {"path": m["path"]}}) + "\n")
        p.stdin.flush()


def request(method="POST", path="/pair/hello", body=b"{}", headers=None):
    c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=10)
    try:
        c.request(method, path, body=body,
                  headers={"Content-Type": "application/json"} if headers is None else headers)
        r = c.getresponse()
        return r.status, dict(r.getheaders()), json.loads(r.read() or b"{}")
    finally:
        c.close()


def refused(what, status, **kw):
    before = len(seen)
    got = request(**kw)[0]
    check(what, got == status and len(seen) == before, "got %s" % got)


relay, hello = start()
check("relay says it is ready", hello == {"ready": PORT}, hello)
threading.Thread(target=serve, args=(relay,), daemon=True).start()

status, headers, body = request()
check("a request reaches the widget and its answer comes back",
      status == 200 and body == {"path": "/pair/hello"}, (status, body))
check("the widget sees the address, path and body",
      seen[-1]["ip"] == "127.0.0.1" and seen[-1]["path"] == "/pair/hello" and seen[-1]["body"] == {})
check("no CORS headers", not any(h.lower().startswith("access-control") for h in headers))
check("the widget chooses the status", request(body=b'{"a":1}')[0] == 201)
check("a charset is allowed",
      request(headers={"Content-Type": "application/json; charset=utf-8"})[0] == 200)
check("4096 bytes is allowed", request(body=b'{"a":"%s"}' % (b"x" * 4088))[0] == 201)
refused("an oversize body is refused", 413, body=b'{"a":"%s"}' % (b"x" * 4089))
refused("an Origin header is refused", 403,
        headers={"Content-Type": "application/json", "Origin": "http://evil.example"})
refused("another content type is refused", 415, headers={"Content-Type": "text/plain"})
refused("no content type is refused", 415, headers={})
refused("an unknown path is refused", 404, path="/admin")
refused("GET is refused", 405, method="GET")
refused("OPTIONS is refused", 405, method="OPTIONS")
refused("a body that is not an object is refused", 400, body=b"[1]")
refused("a body that is not JSON is refused", 400, body=b"{")

began = time.monotonic()
status = request(body=b'{"silent":true}')[0]
check("504 when the widget does not answer", status == 504 and 4 < time.monotonic() - began < 8, status)

idle = [socket.create_connection(("127.0.0.1", PORT), timeout=10) for _ in range(8)]
time.sleep(0.3)
extra = socket.create_connection(("127.0.0.1", PORT), timeout=3)
try:
    closed = extra.recv(1) == b""
except ConnectionError:
    closed = True
except OSError:
    closed = False
check("a connection over the cap is dropped at once", closed)
began = time.monotonic()
check("a silent connection is closed", idle[0].recv(1) == b"" and time.monotonic() - began < 8)
for s in idle + [extra]:
    s.close()
time.sleep(0.5)
check("and the relay still answers afterwards", request()[0] == 200)

second, said = start()
check("a taken port is reported", "error" in said and second.wait(5) == 1, said)

relay.stdin.close()
try:
    check("closing stdin ends it", relay.wait(5) == 0)
except subprocess.TimeoutExpired:
    relay.kill()
    check("closing stdin ends it", False)

print("relay: %d passed, %d failed" % (passed, failed))
sys.exit(1 if failed else 0)
