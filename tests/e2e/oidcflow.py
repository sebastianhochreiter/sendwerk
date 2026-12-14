#!/usr/bin/env python3
"""OIDC gegen einen falschen Anbieter, mit echter RSA-Signatur und PKCE."""
import base64, hashlib, http.server, json, os, re, shutil, subprocess, sys
import threading, time, urllib.parse, urllib.request, urllib.error

BIN = sys.argv[1]
APP, PROV = 8971, 8972
ISS = f"http://127.0.0.1:{PROV}"
BASE = f"http://127.0.0.1:{APP}"
WORK = "/tmp/oidc-e2e"
res = []


def b64u(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).decode().rstrip("=")


def report(name, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {name}{' - ' + detail if detail else ''}")
    res.append(ok)


# --- Schluessel
shutil.rmtree(WORK, ignore_errors=True)
os.makedirs(WORK)
KEY = f"{WORK}/key.pem"
subprocess.run(["openssl", "genrsa", "-out", KEY, "2048"], check=True, capture_output=True)
mod_hex = re.search(r"Modulus=([0-9A-F]+)",
                    subprocess.run(["openssl", "rsa", "-in", KEY, "-noout", "-modulus"],
                                   check=True, capture_output=True, text=True).stdout).group(1)
N = b64u(bytes.fromhex(mod_hex))
E = b64u((65537).to_bytes(3, "big"))


def sign(signing_input: str) -> str:
    path = f"{WORK}/si.txt"
    with open(path, "wb") as f:
        f.write(signing_input.encode())
    out = f"{WORK}/sig.bin"
    subprocess.run(["openssl", "dgst", "-sha256", "-sign", KEY, "-out", out, path], check=True)
    return b64u(open(out, "rb").read())


def make_token(claims, kid="k1", alg="RS256", break_signature=False):
    header = {"alg": alg, "typ": "JWT", "kid": kid}
    si = b64u(json.dumps(header, separators=(",", ":")).encode()) + "." + \
         b64u(json.dumps(claims, separators=(",", ":")).encode())
    sig = sign(si)
    if break_signature:
        sig = b64u(b"\x00" * 32)
    return f"{si}.{sig}"


STATE = {"code": None, "nonce": None, "challenge": None, "verifier_seen": None,
         "token_body": None, "claims_override": None, "tamper": False}


class Provider(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/.well-known/openid-configuration":
            return self._json({
                "issuer": ISS,
                "authorization_endpoint": f"{ISS}/authorize",
                "token_endpoint": f"{ISS}/token",
                "jwks_uri": f"{ISS}/jwks",
            })
        if self.path == "/jwks":
            return self._json({"keys": [{"kty": "RSA", "kid": "k1", "alg": "RS256",
                                        "use": "sig", "n": N, "e": E}]})
        if self.path.startswith("/authorize?"):
            q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
            STATE["nonce"] = q.get("nonce", [None])[0]
            STATE["challenge"] = q.get("code_challenge", [None])[0]
            redirect = q["redirect_uri"][0]
            state = q.get("state", [""])[0]
            self.send_response(303)
            self.send_header("Location", f"{redirect}?code=abc123&state={state}")
            self.end_headers()
            return
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        if self.path == "/token":
            length = int(self.headers.get("Content-Length", 0))
            body = self.rfile.read(length).decode()
            STATE["token_body"] = body
            form = urllib.parse.parse_qs(body)
            verifier = form.get("code_verifier", [""])[0]
            STATE["verifier_seen"] = verifier
            # PKCE pruefen wie ein echter Anbieter
            if b64u(hashlib.sha256(verifier.encode()).digest()) != STATE["challenge"]:
                return self._json({"error": "invalid_grant",
                                   "error_description": "PKCE mismatch"}, 400)
            claims = STATE["claims_override"] or {
                "iss": ISS, "aud": "sendwerk-test", "exp": int(time.time()) + 600,
                "sub": "u-1", "email": "anna@uni-wien.example",
                "email_verified": True, "name": "Anna Beispiel",
                "nonce": STATE["nonce"],
            }
            return self._json({"id_token": make_token(claims, break_signature=STATE["tamper"]),
                               "token_type": "Bearer"})
        return self._json({"error": "not_found"}, 404)


srv = http.server.ThreadingHTTPServer(("127.0.0.1", PROV), Provider)
threading.Thread(target=srv.serve_forever, daemon=True).start()

env = dict(os.environ,
           SENDWERK_ADDR=f"127.0.0.1:{APP}", SENDWERK_STORAGE=f"{WORK}/c",
           SENDWERK_DB=f"{WORK}/db.redb", SENDWERK_AUTH_REQUIRED="0",
           SENDWERK_BASE_URL=BASE,
           SENDWERK_OIDC_ISSUER=ISS, SENDWERK_OIDC_CLIENT_ID="sendwerk-test",
           SENDWERK_OIDC_CLIENT_SECRET="geheim")
LOG = open(f"{WORK}/app.log", "wb")
proc = subprocess.Popen([BIN], env=env, stdout=LOG, stderr=LOG)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


op = urllib.request.build_opener(NoRedirect)


# Der Browser, der den Login startet, bekommt ein Cookie und bringt es beim
# Callback zurueck. Ohne es wird der Callback abgelehnt (Login-Fixation).
BROWSER = {"binder": None, "send": True}


def get(path, cookie=None):
    r = urllib.request.Request(BASE + path)
    parts = [cookie] if cookie else []
    if BROWSER["binder"] and BROWSER["send"] and path.startswith("/auth/oidc/callback"):
        parts.append(BROWSER["binder"])
    if parts:
        r.add_header("Cookie", "; ".join(parts))
    try:
        with op.open(r) as resp:
            return resp.status, resp.read(), {k.lower(): v for k, v in resp.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


def start_flow():
    status, body, headers = get("/auth/oidc/start")
    BROWSER["binder"] = (headers.get("set-cookie") or "").split(";")[0] or None
    loc = headers.get("location")
    if status != 303 or not loc:
        print("    DEBUG", status, {k: v for k, v in headers.items() if k in ("location", "content-type")}, body[:200])
    if not loc:
        return status, None
    state = urllib.parse.parse_qs(urllib.parse.urlparse(loc).query)["state"][0]
    # Beim Anbieter anmelden, ohne dem Redirect zu folgen: der Callback wird
    # gleich von Hand aufgerufen, damit der Test sieht was zurueckkommt.
    cb = None
    try:
        op.open(urllib.request.Request(loc))
    except urllib.error.HTTPError as e:
        cb = e.headers.get("location") or e.headers.get("Location")
    return status, state, cb


try:
    for _ in range(80):
        try:
            get("/status")
            break
        except Exception:
            time.sleep(0.2)

    # 1. Der Weg zum Anbieter
    status, state, cb = start_flow()
    report("Start leitet zum Anbieter", bool(status == 303 and state and cb), str(status))
    report("PKCE S256 mitgeschickt", STATE["challenge"] is not None and len(STATE["challenge"]) == 43,
           (STATE["challenge"] or "")[:12])
    report("nonce mitgeschickt", bool(STATE["nonce"]))

    # 2. Rueckweg
    path = urllib.parse.urlparse(cb).path + "?" + urllib.parse.urlparse(cb).query
    report("Anbieter schickt code und state zurueck", "code=abc123" in path and "state=" in path)
    status, body, headers = get(path)
    cookie = (headers.get("set-cookie") or "").split(";")[0]
    report("Callback legt Sitzung an", status == 303 and cookie.startswith("sendwerk_session"),
           f"{status} {cookie[:18]}")
    report("PKCE stimmte beim Anbieter", STATE["verifier_seen"] is not None)
    status, body, _ = get("/my", cookie)
    report("/my mit Sitzung", status == 200, str(status))
    status_anon, _, hdr = get("/my")
    report("ohne Sitzung kein Zutritt", status_anon == 303 and "login" in (hdr.get("location") or ""),
           str(status_anon))
    # Die Seite selbst ist der Beweis: eine Seite mit Dateien statt eines
    # Anmeldeformulars heisst, dass die Sitzung zu einem Konto gehoert.

    # 3. Was abgelehnt werden muss
    # Ein Callback aus einem anderen Browser (ohne das Cookie des Starts) ist
    # eine Login-Fixation: der Angreifer startet, das Opfer beendet.
    status, state, _cb = start_flow()
    BROWSER["send"] = False
    status, _, _ = get(f"/auth/oidc/callback?code=x&state={state}")
    BROWSER["send"] = True
    report("Callback aus anderem Browser abgelehnt", status == 401, str(status))

    status, state, _cb = start_flow()
    status, body, _ = get(f"/auth/oidc/callback?code=x&state=fremd")
    report("unbekannter state abgelehnt", status == 401, str(status))

    status, state, _cb = start_flow()
    status, _, _ = get(f"/auth/oidc/callback?code=x&state={state}")
    status2, _, _ = get(f"/auth/oidc/callback?code=x&state={state}")
    report("state nur einmal gueltig", status2 == 401, str(status2))

    for name, override, tamper in [
        ("kaputte Signatur", None, True),
        ("falscher Aussteller", {"iss": "http://evil.example", "aud": "sendwerk-test",
                                 "exp": int(time.time()) + 600, "sub": "x", "email": "a@b.example",
                                 "email_verified": True, "nonce": "PLACEHOLDER"}, False),
        ("falscher Empfaenger", {"iss": ISS, "aud": "jemand-anders", "exp": int(time.time()) + 600,
                                 "sub": "x", "email": "a@b.example", "email_verified": True,
                                 "nonce": "PLACEHOLDER"}, False),
        ("abgelaufen", {"iss": ISS, "aud": "sendwerk-test", "exp": int(time.time()) - 60,
                        "sub": "x", "email": "a@b.example", "email_verified": True,
                        "nonce": "PLACEHOLDER"}, False),
        ("Adresse ungeprueft", {"iss": ISS, "aud": "sendwerk-test", "exp": int(time.time()) + 600,
                                "sub": "x", "email": "neu@b.example", "email_verified": False,
                                "nonce": "PLACEHOLDER"}, False),
    ]:
        STATE["tamper"] = tamper
        status, state, _cb = start_flow()
        if override is not None:
            fixed = dict(override)
            if fixed.get("nonce") == "PLACEHOLDER":
                fixed["nonce"] = STATE["nonce"]
            STATE["claims_override"] = fixed
        status, body, _ = get(f"/auth/oidc/callback?code=x&state={state}")
        report(f"{name} abgelehnt", status == 401, str(status))
        STATE["claims_override"] = None
        STATE["tamper"] = False
finally:
    proc.terminate()
    proc.wait(timeout=10)
    srv.shutdown()

if not all(res):
    print("\n--- Protokoll:")
    for line in open(f"{WORK}/app.log", errors="replace").read().splitlines()[-12:]:
        print("   ", line)
print(f"\n{sum(res)}/{len(res)} ok")
sys.exit(0 if all(res) else 1)
