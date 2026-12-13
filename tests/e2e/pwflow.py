#!/usr/bin/env python3
"""Passwort auf einem Link: Tor, Entsperrung, Download, zweiter Download."""
import http.cookiejar, json, sys, urllib.request, urllib.parse

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8941"
results = []


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


def opener(jar):
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


def call(op, path, data=None, raw=None, ctype=None, method=None):
    body = raw
    if data is not None:
        body = urllib.parse.urlencode(data).encode()
        ctype = "application/x-www-form-urlencoded"
    req = urllib.request.Request(BASE + path, data=body, method=method or ("POST" if body else "GET"))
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


anon_jar = http.cookiejar.CookieJar()
anon = opener(anon_jar)
strict = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(anon_jar), NoRedirect)

# Transfer mit Passwort anlegen
status, body, _ = call(anon, "/rest/transfer", raw=json.dumps({"validity_days": 7, "password": "geheim123"}).encode(), ctype="application/json")
report("Transfer mit Passwort", status == 200, f"{status}")
tid = json.loads(body)["id"]

# Datei und Chunk
data = b"hallo welt\n" * 100
status, body, _ = call(anon, f"/rest/transfer/{tid}/file", raw=json.dumps({"name": "probe.txt", "size": len(data)}).encode(), ctype="application/json")
entry = json.loads(body)
report("Datei angelegt", status == 200, f"{status}")
status, _, _ = call(anon, f"/rest/transfer/{tid}/file/{entry['file_id']}/chunk/0", raw=data, method="PUT", ctype="application/octet-stream")
report("chunk", status == 204, str(status))
status, _, _ = call(anon, f"/rest/transfer/{tid}/complete", raw=b"{}", ctype="application/json")
report("complete", status == 200, str(status))

# Gesperrte Seite und gesperrter Download
status, body, _ = call(anon, f"/t/{tid}/")
report("Seite verlangt Passwort", status == 401 and "Passwort" in body.decode(), str(status))
status, body, _ = call(anon, f"/download/{tid}/{entry['file_id']}")
report("Download ohne Passwort verweigert", status == 401, f"{status} {body[:60]}")
status, body, _ = call(anon, f"/t/{tid}/zip")
report("ZIP ohne Passwort verweigert", status == 401, str(status))

# Falsches, dann richtiges Passwort
status, _, _ = call(strict, f"/t/{tid}/unlock", {"password": "falsch"})
report("falsches Passwort abgelehnt", status == 401, str(status))
status, _, headers = call(strict, f"/t/{tid}/unlock", {"password": "geheim123"})
report("richtiges Passwort", status == 303 and any(c.name == "sendwerk_share" for c in anon_jar), str(status))

# Jetzt geht es
status, body, _ = call(anon, f"/t/{tid}/")
report("Seite offen", status == 200 and "probe.txt" in body.decode(), str(status))
status, body, _ = call(anon, f"/download/{tid}/{entry['file_id']}")
report("Download byte-gleich", status == 200 and body == data, f"{status} {len(body)} B")

# Ein zweiter Client ohne Cookie bleibt draussen
fremd = opener(http.cookiejar.CookieJar())
status, _, _ = call(fremd, f"/download/{tid}/{entry['file_id']}")
report("fremder Client bleibt draussen", status == 401, str(status))

print(f"\n{sum(results)}/{len(results)} ok")
sys.exit(0 if all(results) else 1)
