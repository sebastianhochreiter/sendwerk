#!/usr/bin/env python3
"""Zweiter Durchlauf: Passwort, Download-Limit, Gesamtkontingent, Drossel."""
import http.cookiejar, json, os, re, sys, urllib.request, urllib.parse

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8931"
results = []


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


def opener(jar):
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


def call(op, path, data=None, raw=None, ctype=None, method=None, base=None):
    url = (base or BASE) + path
    body = raw
    if data is not None:
        body = urllib.parse.urlencode(data).encode()
        ctype = "application/x-www-form-urlencoded"
    req = urllib.request.Request(url, data=body, method=method or ("POST" if body else "GET"))
    if ctype:
        req.add_header("Content-Type", ctype)
    try:
        with op.open(req) as r:
            return r.status, r.read(), {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


def report(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' — ' + detail if detail else ''}")
    results.append(ok)


def call_nr(op, path, data):
    body = urllib.parse.urlencode(data).encode()
    req = urllib.request.Request(BASE + path, data=body, method="POST")
    req.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        with op.open(req) as r:
            return r.status, r.read(), {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


owner_jar = http.cookiejar.CookieJar()
owner = opener(owner_jar)
anon_jar = http.cookiejar.CookieJar()
anon = opener(anon_jar)

call(owner, "/auth/register", {"email": "zwei@example.org", "password": "einlangespasswort123"})
call(owner, "/auth/login", {"email": "zwei@example.org", "password": "einlangespasswort123"})

# Anfrage mit Passwort, einem Download und 2 MB Gesamtdeckel
owner_nr = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(owner_jar), NoRedirect)
status, body, headers = call_nr(owner_nr, "/requests", {
    "title": "Geschuetzt", "message": "Bitte ein PDF.", "days": "5",
    "max_files": "2", "min_kb": "0", "max_mb": "2", "total_mb": "2",
    "allowed": "pdf", "preview": "1", "notify": "1", "remind_days": "0",
    "max_downloads": "1", "password": "geheim123", "lang": "de",
})
owner_id = headers.get("location", "").rsplit("/", 1)[-1]
report("Anfrage mit Passwort", status == 303 and owner_id != "", f"{status}")
page = call(owner, f"/requests/{owner_id}")[1].decode()
token = re.search(r"/r/([0-9a-f]+)", page).group(1)

# Ohne Passwort: 401 und Formular
status, body, _ = call(anon, f"/r/{token}")
report("Seite verlangt Passwort", status == 401 and "Passwort" in body.decode(), str(status))

# Falsches Passwort
status, _, _ = call(anon, f"/r/{token}/unlock", {"password": "falsch"})
report("falsches Passwort abgelehnt", status == 401, str(status))

# Richtiges Passwort
anon_nr = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(anon_jar), NoRedirect)
status, _, headers = call_nr(anon_nr, f"/r/{token}/unlock", {"password": "geheim123"})
report("richtiges Passwort", status == 303 and any(c.name == "sendwerk_req" for c in anon_jar), str(status))

# Kein Cookie: kein Upload
payload = json.dumps({"files": [{"name": "a.pdf", "size": 10}]}).encode()
status, body, _ = call(opener(http.cookiejar.CookieJar()), f"/r/{token}/begin", raw=payload, ctype="application/json")
report("Upload ohne Entsperrung abgelehnt", status == 401, f"{status} {body[:60]}")

# Gesamtdeckel: 3 MB angekuendigt bei 2 MB Deckel
payload = json.dumps({"files": [{"name": "gross.pdf", "size": 3 * 1024 * 1024}]}).encode()
status, body, _ = call(anon, f"/r/{token}/begin", raw=payload, ctype="application/json")
report("Gesamtdeckel greift", status in (409, 422), f"{status} {body[:60]}")

# Richtiger Upload
data = b"%PDF-1.4\n" + b"x" * 4000
payload = json.dumps({"files": [{"name": "vertrag.pdf", "size": len(data)}]}).encode()
status, body, _ = call(anon, f"/r/{token}/begin", raw=payload, ctype="application/json")
plan = json.loads(body)
report("begin entsperrt", status == 200, f"{status}")
slot = plan["files"][0]
status, _, _ = call(anon, f"/r/{token}/{slot['file_id']}/0", raw=data, method="PUT", ctype="application/octet-stream")
report("chunk", status == 204, str(status))
payload = json.dumps({"transfer": plan["transfer"]}).encode()
status, body, _ = call(anon, f"/r/{token}/done", raw=payload, ctype="application/json")
report("done", status == 200, f"{status} {body[:40]}")

# Download-Limit 1: erster geht, zweiter nicht
status, body, _ = call(anon, f"/download/{plan['transfer']}/{slot['file_id']}")
report("erster Download", status == 200 and body == data, f"{status} {len(body)} B")
status, body, _ = call(anon, f"/download/{plan['transfer']}/{slot['file_id']}")
report("zweiter Download abgelehnt", status == 403, f"{status} {body[:60]}")

# Gesamtkontingent allein, ohne Grenze pro Datei
_, _, h2 = call_nr(owner_nr, "/requests", {
    "title": "Nur Gesamt", "days": "5", "max_files": "0", "min_kb": "0", "max_mb": "0",
    "total_mb": "1", "allowed": "", "preview": "1", "notify": "1", "remind_days": "0",
    "max_downloads": "0", "password": "", "lang": "de",
})
id2 = h2.get("location", "").rsplit("/", 1)[-1]
page = call(owner, f"/requests/{id2}")[1].decode()
found = re.findall(r"/r/([0-9a-f]+)", page)
token2 = found[0] if found else ""
payload = json.dumps({"files": [{"name": "zwei.bin", "size": 2 * 1024 * 1024}]}).encode()
status, body, _ = call(opener(http.cookiejar.CookieJar()), f"/r/{token2}/begin", raw=payload, ctype="application/json")
report("Gesamtkontingent allein greift", status == 409, f"{status} {body[:70]}")

print(f"\n{sum(results)}/{len(results)} ok")
sys.exit(0 if all(results) else 1)
