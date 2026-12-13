#!/usr/bin/env python3
"""Ein falscher clamd, ein echter Upload: Treffer muss den Transfer sperren."""
import json, os, shutil, socket, subprocess, sys, threading, time, urllib.request, urllib.error

BIN = sys.argv[1]
PORT = 8951
CLAM = 8952
BASE = f"http://127.0.0.1:{PORT}"

# --- falscher clamd, der das INSTREAM-Protokoll spricht
def clamd():
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", CLAM))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            head = conn.recv(10)
            if head != b"zINSTREAM\0":
                continue
            data = b""
            while True:
                raw = conn.recv(4)
                if len(raw) < 4:
                    break
                n = int.from_bytes(raw, "big")
                if n == 0:
                    break
                block = b""
                while len(block) < n:
                    block += conn.recv(n - len(block))
                data += block
            if b"EICAR" in data:
                conn.sendall(b"stream: Eicar-Test-Signature FOUND\0")
            else:
                conn.sendall(b"stream: OK\0")

threading.Thread(target=clamd, daemon=True).start()
time.sleep(0.3)

work = "/tmp/scan-e2e"
shutil.rmtree(work, ignore_errors=True)
os.makedirs(work)
env = dict(os.environ,
           SENDWERK_ADDR=f"127.0.0.1:{PORT}",
           SENDWERK_STORAGE=f"{work}/chunks",
           SENDWERK_DB=f"{work}/db.redb",
           SENDWERK_AUTH_REQUIRED="0",
           SENDWERK_BASE_URL=BASE,
           SENDWERK_CLAMAV_ADDR=f"127.0.0.1:{CLAM}")
proc = subprocess.Popen([BIN], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
res = []


def report(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' — ' + detail if detail else ''}")
    res.append(ok)


def req(path, obj=None, raw=None, ctype="application/json", method=None):
    data = raw if raw is not None else (json.dumps(obj).encode() if obj is not None else None)
    r = urllib.request.Request(BASE + path, data=data, method=method or ("POST" if data else "GET"))
    if data:
        r.add_header("Content-Type", ctype)
    try:
        with urllib.request.urlopen(r) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


try:
    for _ in range(60):
        try:
            req("/status")
            break
        except Exception:
            time.sleep(0.2)

    def upload(name, payload, want):
        tr = json.loads(req("/rest/transfer", {"validity_days": 7})[1])
        tid = tr["id"]
        f = json.loads(req(f"/rest/transfer/{tid}/file", {"name": name, "size": len(payload)})[1])
        req(f"/rest/transfer/{tid}/file/{f['file_id']}/chunk/0", raw=payload,
            ctype="application/octet-stream", method="PUT")
        status, body = req(f"/rest/transfer/{tid}/complete", {})
        text = body.decode(errors="replace")
        if status == 200:
            report(f"{name} sauber durchgelassen", want == "clean", str(status))
        else:
            report(f"{name} abgewiesen: {status} {text[:70]}", want == "infected", str(status))
        # nach einem Treffer darf der Link nichts mehr liefern
        page, html = req(f"/t/{tid}/")
        shown = name.encode() in html
        if want == "infected":
            report(f"  Datei nicht mehr sichtbar (Seite {page})", not shown, "sichtbar!" if shown else "ok")
        else:
            report(f"  Datei sichtbar (Seite {page})", shown, str(page))
        return status

    upload("harmlos.txt", b"nur text, keine signatur", "clean")
    upload("boese.txt", b"X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE", "infected")
finally:
    proc.terminate()
    proc.wait(timeout=10)

print(f"\n{sum(res)}/{len(res)} ok")
sys.exit(0 if all(res) else 1)
