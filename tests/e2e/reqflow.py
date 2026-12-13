#!/usr/bin/env python3
"""Durchlauf der Dateianfrage gegen eine echte Instanz."""
import http.cookiejar, json, os, re, sys, urllib.request, urllib.parse, hashlib

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8910"
jar = http.cookiejar.CookieJar()
op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
plain = op


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


no_redirect = urllib.request.build_opener(
    urllib.request.HTTPCookieProcessor(jar), _NoRedirect)


def call_nr(path, data):
    body = urllib.parse.urlencode(data).encode()
    req = urllib.request.Request(BASE + path, data=body, method="POST")
    req.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        with no_redirect.open(req) as r:
            return r.status, r.read(), {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


def call(path, data=None, method=None, raw=None, ctype=None):
    url = BASE + path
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
    return ok


results = []
email = "anfrage@example.org"
call("/auth/register", {"email": email, "password": "einlangespasswort123"})
status, body, _ = call("/auth/login", {"email": email, "password": "einlangespasswort123"})
results.append(report("Anmeldung", status in (200, 303), f"{status}"))

status, body, _ = call("/requests/new")
results.append(report("Formular", status == 200 and b"Dateien anfordern" in body, f"{status}"))

status, body, headers = call_nr("/requests", {
    "title": "Vertrag Seite 4",
    "message": "Bitte unterschrieben zurueck.",
    "days": "10",
    "max_files": "1",
    "min_kb": "0",
    "max_mb": "1",
    "allowed": "pdf",
    "blocked": "exe",
    "preview": "1",
    "notify": "1",
    "remind_days": "2",
    "invited": "",
    "lang": "de",
})
location = headers.get("location", "")
results.append(report("Anfrage angelegt", status in (200, 303) and "/requests/" in location, f"{status} {location}"))

owner_id = location.rsplit("/", 1)[-1]
status, body, _ = call(f"/requests/{owner_id}")
page = body.decode()
match = re.search(r"/r/([0-9a-f]+)", page)
token = match.group(1) if match else ""
results.append(report("Besitzerseite zeigt Link", status == 200 and bool(token), token[:8]))

status, body, _ = call(f"/r/{token}")
public = body.decode()
results.append(report("oeffentliche Seite", status == 200 and "Vertrag Seite 4" in public and "pdf" in public))

# Zu gross und falscher Typ muessen abgelehnt werden
payload = json.dumps({"files": [{"name": "text.txt", "size": 12}]}).encode()
status, body, _ = call(f"/r/{token}/begin", raw=payload, ctype="application/json")
results.append(report("falscher Typ abgelehnt", status == 422, f"{status} {body[:70]}"))

payload = json.dumps({"files": [{"name": "gross.pdf", "size": 2 * 1024 * 1024}]}).encode()
status, body, _ = call(f"/r/{token}/begin", raw=payload, ctype="application/json")
results.append(report("zu gross abgelehnt", status == 422, f"{status} {body[:70]}"))

# Richtiger Upload
data = b"%PDF-1.4\n" + b"x" * 5000
payload = json.dumps({"files": [{"name": "vertrag.pdf", "size": len(data)}]}).encode()
status, body, _ = call(f"/r/{token}/begin", raw=payload, ctype="application/json")
plan = json.loads(body) if status < 400 else {}
results.append(report("begin", status == 200, f"{status} {str(plan)[:90]}"))
slot = plan["files"][0]
part = 0
start = 0
while start < len(data):
    piece = data[start:start + slot["chunk_size"]]
    status, body, _ = call(f"/r/{token}/{slot['file_id']}/{part}", raw=piece, method="PUT",
                           ctype="application/octet-stream")
    if status != 204:
        results.append(report(f"chunk {part}", False, f"{status} {body[:80]}"))
        break
    start += slot["chunk_size"]
    part += 1

payload = json.dumps({"transfer": plan["transfer"]}).encode()
status, body, _ = call(f"/r/{token}/done", raw=payload, ctype="application/json")
results.append(report("done", status == 200, f"{status} {body[:80]}"))

status, body, _ = call(f"/requests/{owner_id}")
page = body.decode()
results.append(report("Datei liegt beim Besitzer", status == 200 and "vertrag.pdf" in page))

# Vorschau inline
status, body, headers = call(f"/r/{token}/file/{slot['file_id']}/view")
results.append(report("Vorschau inline", status == 200 and headers.get("content-disposition", "").startswith("inline"),
                      headers.get("content-disposition", "")[:40]))
results.append(report("Vorschau bytes gleich", hashlib.sha256(body).hexdigest() == hashlib.sha256(data).hexdigest()))

# Download
status, body, _ = call(f"/download/{plan['transfer']}/{slot['file_id']}")
results.append(report("Download identisch", status == 200 and body == data, f"{status} {len(body)} B"))

# Zweite Datei: Limit 1
payload = json.dumps({"files": [{"name": "zweite.pdf", "size": 10}]}).encode()
status, body, _ = call(f"/r/{token}/begin", raw=payload, ctype="application/json")
results.append(report("Limit greift", status == 409, f"{status} {body[:60]}"))

# Schliessen
status, body, _ = call(f"/requests/{owner_id}/close", raw=b"", method="POST")
status, body, _ = call(f"/r/{token}")
results.append(report("geschlossen zeigt Hinweis", status == 200 and "geschlossen" in body.decode()))

# Unbekannter Token
status, _, _ = call("/r/000000000000")
results.append(report("unbekannter Link 404", status == 404, str(status)))

print(f"\n{sum(results)}/{len(results)} ok")
sys.exit(0 if all(results) else 1)
