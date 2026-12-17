#!/usr/bin/env python3
"""Durchlauf der Gast-Gutscheine gegen eine echte Instanz mit AUTH_REQUIRED=1."""
import http.cookiejar, json, re, sys, urllib.error, urllib.parse, urllib.request

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8935"
CODE = sys.argv[2] if len(sys.argv) > 2 else ""


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def opener():
    jar = http.cookiejar.CookieJar()
    return jar, urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))


issuer_jar, issuer = opener()
guest_jar, guest = opener()
anon_jar, anon = opener()
issuer_nr = urllib.request.build_opener(
    urllib.request.HTTPCookieProcessor(issuer_jar), _NoRedirect)
anon_nr = urllib.request.build_opener(
    urllib.request.HTTPCookieProcessor(anon_jar), _NoRedirect)


def call(op, path, data=None, method=None, raw=None, json_body=None):
    headers = {}
    if json_body is not None:
        raw = json.dumps(json_body).encode()
        headers["Content-Type"] = "application/json"
    elif data is not None:
        raw = urllib.parse.urlencode(data).encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    req = urllib.request.Request(BASE + path, data=raw, method=method or ("POST" if raw is not None else "GET"), headers=headers)
    try:
        with op.open(req) as r:
            return r.status, r.read(), {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


def call_nr(op, path, data=None):
    body = urllib.parse.urlencode(data).encode() if data is not None else None
    req = urllib.request.Request(BASE + path, data=body,
                                 method="POST" if body is not None else "GET")
    if body is not None:
        req.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        with op.open(req) as r:
            return r.status, r.read(), {k.lower(): v for k, v in r.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


results = []


def check(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' - ' + detail if detail else ''}")
    results.append(ok)


query_access = urllib.parse.urlencode({"code": CODE}).encode()
if CODE:
    for jar_op in (issuer, anon):
        req = urllib.request.Request(BASE + "/access", data=query_access, method="POST")
        req.add_header("Content-Type", "application/x-www-form-urlencoded")
        try:
            with jar_op.open(req):
                pass
        except urllib.error.HTTPError:
            pass

email = "voucher-owner@example.org"
password = "einlangespasswort123"
status, _, _ = call(issuer, "/auth/register", {"email": email, "password": password})
check("issuer registers", status in (200, 303), str(status))
status, _, _ = call(issuer, "/auth/login", {"email": email, "password": password})
check("issuer signs in", status in (200, 303), str(status))

# A fresh visitor without a voucher must hit the login gate.
status, _, headers = call_nr(anon_nr, "/")
check("index without voucher redirects to login", status == 303 and "/login" in headers.get("location", ""), f"{status} {headers.get('location', '')}")

status, _, headers = call_nr(issuer_nr, "/vouchers", {"label": "Steuerunterlagen", "days": "7", "max_uses": "2"})
check("voucher created", status == 303 and "voucher_created" in headers.get("location", ""), f"{status} {headers.get('location', '')}")
status, body, _ = call(issuer, "/my")
html = body.decode()
match = re.search(r"/v/([a-f0-9]{8,})", html)
token = match.group(1) if match else ""
check("voucher link on /my", bool(token), token[:8])

# Guest opens the link, gets the cookie and sees the upload page.
status, body, _ = call(guest, f"/v/{token}")
page = body.decode()
check("guest lands on upload page", status == 200 and "Gastzugang" in page and "Gastzugänge" not in page, str(status))
check("guest page has no account links", "Meine Transfers" not in page and "Abmelden" not in page, "")

# A guest without cookie cannot create a transfer, even though the instance is open to sign in.
status, _, _ = call(anon, "/rest/transfer", json_body={"validity_days": 7, "max_downloads": 2, "encrypted": False, "recipients": [], "lang": "de"})
check("no voucher means no transfer", status == 401, str(status))

status, body, _ = call(guest, "/rest/transfer", json_body={"validity_days": 7, "max_downloads": 2, "encrypted": False, "recipients": [], "lang": "de"})
transfer = json.loads(body).get("id", "") if status == 200 else ""
check("guest creates transfer", status == 200 and bool(transfer), str(status))

payload = b"guest voucher payload\n"
status, body, _ = call(guest, f"/rest/transfer/{transfer}/file", json_body={"name": "gast.txt", "size": len(payload)})
file_id = json.loads(body).get("file_id", "") if status == 200 else ""
check("guest adds file", status == 200 and bool(file_id), str(status))
if file_id:
    req = urllib.request.Request(BASE + f"/rest/transfer/{transfer}/file/{file_id}/chunk/0", data=payload, method="PUT")
    try:
        with guest.open(req) as r:
            status = r.status
    except urllib.error.HTTPError as e:
        status = e.code
    check("guest uploads chunk", status == 204 or status == 200, str(status))
    status, _, _ = call(guest, f"/rest/transfer/{transfer}/complete", json_body={})
    check("guest completes transfer", status == 200, str(status))
    status, body, _ = call(anon, f"/download/{transfer}/{file_id}")
    check("link downloads the uploaded bytes", status == 200 and body == payload, str(status))

# The voucher is owned by the issuer and appears in their transfer list.
status, body, _ = call(issuer, "/my")
check("issuer sees the guest transfer", transfer.encode() in body, str(status))

status, body, _ = call(guest, "/rest/transfer", json_body={"validity_days": 7, "max_downloads": 0, "encrypted": False, "recipients": [], "lang": "de"})
check("second voucher use works", status == 200, str(status))
status, _, _ = call(guest, "/rest/transfer", json_body={"validity_days": 7, "max_downloads": 0, "encrypted": False, "recipients": [], "lang": "de"})
check("third use is refused", status == 403, str(status))

# Revoke from /my; the old link stops working immediately.
status, body, _ = call(issuer, "/my")
html = body.decode()
revoke = re.search(r"/vouchers/([^/]+)/revoke", html)
check("voucher appears with a revoke action", bool(revoke), "")
if revoke:
    status, _, headers = call_nr(issuer_nr, f"/vouchers/{revoke.group(1)}/revoke", {})
    check("voucher revoked", status == 303 and "voucher_revoked" in headers.get("location", ""), f"{status} {headers.get('location', '')}")
status, _, _ = call(anon_nr, f"/v/{token}")
check("revoked voucher link is gone", status == 404, str(status))

failed = sum(1 for ok in results if not ok)
print(f"\n{len(results) - failed}/{len(results)} checks passed")
sys.exit(1 if failed else 0)
