#!/usr/bin/env python3
"""Marke: Name, Farbe, Logo, Beschreibung des Absenders."""
import json, os, re, shutil, subprocess, sys, time, urllib.request

BIN, PORT = sys.argv[1], 8961
BASE = f"http://127.0.0.1:{PORT}"
work = "/tmp/brand-e2e"
shutil.rmtree(work, ignore_errors=True)
os.makedirs(work)
env = dict(os.environ,
           SENDWERK_ADDR=f"127.0.0.1:{PORT}", SENDWERK_STORAGE=f"{work}/c",
           SENDWERK_DB=f"{work}/db.redb", SENDWERK_AUTH_REQUIRED="0",
           SENDWERK_BASE_URL=BASE,
           SENDWERK_BRAND_NAME="Kanzlei Berger",
           SENDWERK_BRAND_COLOR="#0b7a4b",
           SENDWERK_BRAND_LOGO="https://example.org/logo.svg",
           SENDWERK_BRAND_FOOTER="Berger Rechtsanwaelte, Wien")
p = subprocess.Popen([BIN], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
ok = []


def req(path, obj=None, raw=None, ctype="application/json", method=None):
    data = raw if raw is not None else (json.dumps(obj).encode() if obj is not None else None)
    r = urllib.request.Request(BASE + path, data=data, method=method or ("POST" if data else "GET"))
    if data:
        r.add_header("Content-Type", ctype)
    with urllib.request.urlopen(r) as resp:
        return resp.status, resp.read()


def check(name, cond, detail=""):
    print(f"  {'ok  ' if cond else 'FAIL'} {name}{' — ' + detail if detail else ''}")
    ok.append(cond)


try:
    for _ in range(80):
        try:
            req("/status")
            break
        except Exception:
            time.sleep(0.2)

    tr = json.loads(req("/rest/transfer", {"validity_days": 7,
                                          "description": "Die Unterlagen zum Termin am Montag."})[1])
    tid = tr["id"]
    f = json.loads(req(f"/rest/transfer/{tid}/file", {"name": "vertrag.txt", "size": 5})[1])
    req(f"/rest/transfer/{tid}/file/{f['file_id']}/chunk/0", raw=b"hallo",
        ctype="application/octet-stream", method="PUT")
    req(f"/rest/transfer/{tid}/complete", {})

    status, body = req(f"/t/{tid}/")
    html = body.decode()
    check("Seite 200", status == 200, str(status))
    check("eigener Name im Titel", "Kanzlei Berger" in re.search(r"<title>(.*?)</title>", html).group(1))
    check("kein Sendwerk mehr im Kopf", ">Sendwerk<" not in html)
    check("Akzentfarbe gesetzt", "--accent:#0b7a4b" in html)
    check("Logo statt Buchstabe", 'class="logo" src="https://example.org/logo.svg"' in html)
    check("Beschreibung des Absenders", "Die Unterlagen zum Termin am Montag." in html)
    check("Fusszeile ersetzt", "Berger Rechtsanwaelte, Wien" in html)
finally:
    p.terminate()
    p.wait(timeout=10)

print(f"\n{sum(ok)}/{len(ok)} ok")
sys.exit(0 if all(ok) else 1)
