#!/usr/bin/env python3
"""Downloadlimit: was ein Browser sieht, und was ein JSON-Client sieht."""
import json, os, shutil, socket, struct, subprocess, sys, time, urllib.request, urllib.error

BIN = sys.argv[1]
PORT = 8985
BASE = f"http://127.0.0.1:{PORT}"
WORK = "/tmp/limit-e2e"
res = []


def report(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' - ' + detail if detail else ''}")
    res.append(ok)


def req(path, obj=None, raw=None, ctype="application/json", method=None, accept=None):
    data = raw if raw is not None else (json.dumps(obj).encode() if obj is not None else None)
    r = urllib.request.Request(BASE + path, data=data, method=method or ("POST" if data else "GET"))
    if data:
        r.add_header("Content-Type", ctype)
    if accept:
        r.add_header("Accept", accept)
    try:
        with urllib.request.urlopen(r) as resp:
            return resp.status, resp.read(), {k.lower(): v for k, v in resp.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


shutil.rmtree(WORK, ignore_errors=True)
os.makedirs(WORK)
env = dict(os.environ, SENDWERK_ADDR=f"127.0.0.1:{PORT}", SENDWERK_STORAGE=f"{WORK}/c",
           SENDWERK_DB=f"{WORK}/db.redb", SENDWERK_AUTH_REQUIRED="0", SENDWERK_BASE_URL=BASE)
p = subprocess.Popen([BIN], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

try:
    for _ in range(80):
        try:
            req("/status")
            break
        except Exception:
            time.sleep(0.2)

    tr = json.loads(req("/rest/transfer", {"validity_days": 7, "max_downloads": 1})[1])
    tid = tr["id"]
    f = json.loads(req(f"/rest/transfer/{tid}/file", {"name": "a.txt", "size": 5})[1])
    req(f"/rest/transfer/{tid}/file/{f['file_id']}/chunk/0", raw=b"hallo",
        ctype="application/octet-stream", method="PUT")
    req(f"/rest/transfer/{tid}/complete", {})

    # Ein Download ist erlaubt und verbraucht das Limit
    status, body, hdr = req(f"/download/{tid}/{f['file_id']}", accept="text/html")
    report("erster Download geht", status == 200 and body == b"hallo", str(status))

    # Jetzt ist das Limit weg. Ein Browser muss eine Seite bekommen.
    status, body, hdr = req(f"/download/{tid}/{f['file_id']}", accept="text/html,application/xhtml+xml")
    text = body.decode(errors="replace")
    report("Browser bekommt HTML statt JSON", "text/html" in hdr.get("content-type", ""), hdr.get("content-type", ""))
    report("Seite sagt warum (deutsch)", "Download-Limit" in text, text[:60].replace("\n", " "))
    report("kein roher JSON-Rumpf", not text.lstrip().startswith("{"), text[:40])
    report("Statuscode bleibt 403", status == 403, str(status))

    # ZIP genauso
    status, body, hdr = req(f"/t/{tid}/zip", accept="text/html")
    text = body.decode(errors="replace")
    report("ZIP im Browser: HTML", "text/html" in hdr.get("content-type", "") and not text.lstrip().startswith("{"), str(status))

    # Die Freigabeseite selbst nennt den Grund als Satz
    status, body, hdr = req(f"/t/{tid}/", accept="text/html")
    report("Freigabeseite nennt den Grund", "Download-Limit" in body.decode(errors="replace"), str(status))

    # Ein JSON-Client bekommt weiter JSON, mit Code
    status, body, hdr = req(f"/download/{tid}/{f['file_id']}", accept="application/json")
    try:
        parsed = json.loads(body)
        ok = parsed.get("error") == "download_limit_reached"
    except Exception:
        ok = False
    report("JSON-Client bekommt JSON mit Code", ok and status == 403, f"{status} {body[:40]!r}")

    # Vorschau zaehlt nicht als Download, also darf sie weiter gehen. Was nicht
    # passieren darf: ein roher JSON-Rumpf im Browser.
    status, body, hdr = req(f"/t/{tid}/view/{f['file_id']}", accept="text/html")
    text = body.decode(errors="replace")
    report("Vorschau: nie JSON im Browser", not text.lstrip().startswith("{"), str(status))
finally:
    p.terminate()
    p.wait(timeout=10)

print(f"\n{sum(res)}/{len(res)} ok")
sys.exit(0 if all(res) else 1)
