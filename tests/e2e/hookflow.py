#!/usr/bin/env python3
"""Webhook und OpenAPI gegen eine laufende Instanz."""
import http.server, json, os, shutil, subprocess, sys, threading, time, tempfile, urllib.request

BIN, PORT, HOOKPORT = sys.argv[1], 8981, 8982
BASE = f"http://127.0.0.1:{PORT}"
WORK = tempfile.mkdtemp(prefix="sendwerk-hook-e2e-")
res = []
received = []
received_lock = threading.Lock()
failed_once = set()


class Sink(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        payload = json.loads(body)
        with received_lock:
            received.append(({k.lower(): v for k, v in self.headers.items()}, body.decode()))
            fail = payload["event"] == "transfer.created" and payload["event_id"] not in failed_once
            if fail:
                failed_once.add(payload["event_id"])
        self.send_response(503 if fail else 200)
        self.send_header("Content-Length", "0")
        self.end_headers()


srv = http.server.ThreadingHTTPServer(("127.0.0.1", HOOKPORT), Sink)
threading.Thread(target=srv.serve_forever, daemon=True).start()

env = dict(os.environ,
           SENDWERK_ADDR=f"127.0.0.1:{PORT}", SENDWERK_STORAGE=f"{WORK}/c",
           SENDWERK_DB=f"{WORK}/db.redb", SENDWERK_AUTH_REQUIRED="0",
           SENDWERK_BASE_URL=BASE,
           SENDWERK_WEBHOOK_URL=f"http://127.0.0.1:{HOOKPORT}/haken",
           SENDWERK_WEBHOOK_SECRET="geheim123")
proc = subprocess.Popen([BIN], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def report(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' - ' + detail if detail else ''}")
    res.append(ok)


def req(path, obj=None, raw=None, ctype="application/json", method=None):
    data = raw if raw is not None else (json.dumps(obj).encode() if obj is not None else None)
    r = urllib.request.Request(BASE + path, data=data, method=method or ("POST" if data else "GET"))
    if data:
        r.add_header("Content-Type", ctype)
    with urllib.request.urlopen(r) as resp:
        return resp.status, resp.read()


def event_attempts(name):
    with received_lock:
        return [(h, b) for h, b in received if json.loads(b).get("event") == name]


def wait_for_event(name, count=1, timeout=12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        attempts = event_attempts(name)
        if len(attempts) >= count:
            return attempts
        time.sleep(0.05)
    return event_attempts(name)


try:
    for _ in range(80):
        try:
            req("/status")
            break
        except Exception:
            time.sleep(0.2)

    status, body = req("/openapi.json")
    spec = json.loads(body)
    report("OpenAPI ist JSON", status == 200 and spec["openapi"].startswith("3."), spec["openapi"])
    report("Pfade beschrieben", len(spec["paths"]) >= 8, str(len(spec["paths"])))
    report("Chunk-Upload dokumentiert", "/rest/transfer/{id}/file/{file_id}/chunk/{index}" in spec["paths"])

    tr = json.loads(req("/rest/transfer", {"validity_days": 7})[1])
    tid = tr["id"]
    f = json.loads(req(f"/rest/transfer/{tid}/file", {"name": "a.txt", "size": 5})[1])
    req(f"/rest/transfer/{tid}/file/{f['file_id']}/chunk/0", raw=b"hallo",
        ctype="application/octet-stream", method="PUT")
    req(f"/rest/transfer/{tid}/complete", {})
    # Delivery is asynchronous and durable; wait for success, not a fixed
    # sub-second delay. The sink rejects the first creation attempt.
    completed = wait_for_event("transfer.completed")
    created = wait_for_event("transfer.created", count=2)
    report("Haken beim Anlegen mit Wiederholung", len(created) >= 2, str(len(created)))
    report("Haken beim Abschluss", bool(completed))
    if len(created) >= 2:
        first_headers, first_body = created[0]
        retry_headers, retry_body = created[1]
        report("Identische Event-ID und Nutzdaten", first_body == retry_body and
               first_headers.get("x-sendwerk-event-id") == retry_headers.get("x-sendwerk-event-id") ==
               json.loads(first_body).get("event_id") and bool(first_headers.get("x-sendwerk-event-id")))
    if completed:
        headers, body = completed[0]
        sig = headers.get("x-sendwerk-signature", "")
        import hashlib, hmac as hm
        want = "sha256=" + hm.new(b"geheim123", body.encode(), hashlib.sha256).hexdigest()
        report("Signatur stimmt", sig == want)
        payload = json.loads(body)
        report("Rumpf nennt Bytes", payload.get("bytes") == 5, str(payload.get("bytes")))
        report("Transfer-ID stimmt", payload.get("id") == tid)

    # Download loest den dritten Haken aus, aber nur einmal
    req(f"/download/{tid}/{f['file_id']}")
    req(f"/download/{tid}/{f['file_id']}")
    wait_for_event("transfer.downloaded")
    # Give a second queued delivery a chance to appear; none should exist.
    time.sleep(1.2)
    count = len(event_attempts("transfer.downloaded"))
    report("Download-Haken genau einmal", count == 1, str(count))
finally:
    proc.terminate()
    proc.wait(timeout=10)
    srv.shutdown()
    shutil.rmtree(WORK, ignore_errors=True)

print(f"\n{sum(res)}/{len(res)} ok")
sys.exit(0 if all(res) else 1)
