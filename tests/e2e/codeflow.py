#!/usr/bin/env python3
"""Zugangscode per Mail: Bindung an Adresse und Transfer, 5 Versuche, neuer Code, Einmalgebrauch."""
import email
import http.cookiejar
import json
import os
import re
import shutil
import socket
import socketserver
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

BIN, PORT = sys.argv[1], 8963
BASE = f"http://127.0.0.1:{PORT}"
RECIPIENT = "sachbearbeitung@versicherung.example"
REFERENCE = "Schaden-777123"
FILE_NAME = "befund.txt"
FILE_BODY = b"vertrauliche unterlagen\n" * 20

# --- tiny plain SMTP server that records every message ---------------------
messages = []
messages_lock = threading.Lock()


class SmtpHandler(socketserver.StreamRequestHandler):
    def reply(self, line):
        self.wfile.write((line + "\r\n").encode())
        self.wfile.flush()

    def handle(self):
        self.reply("220 localhost ESMTP fake")
        mail_from = None
        rcpt = []
        while True:
            raw = self.rfile.readline()
            if not raw:
                return
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            upper = line.upper()
            if upper.startswith("EHLO") or upper.startswith("HELO"):
                self.wfile.write(b"250-localhost\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n")
                self.wfile.flush()
            elif upper.startswith("AUTH PLAIN"):
                if len(line.split()) < 3:
                    self.reply("334 ")
                    self.rfile.readline()
                self.reply("235 2.7.0 Authentication successful")
            elif upper.startswith("AUTH LOGIN"):
                self.reply("334 VXNlcm5hbWU6")
                self.rfile.readline()
                self.reply("334 UGFzc3dvcmQ6")
                self.rfile.readline()
                self.reply("235 2.7.0 Authentication successful")
            elif upper.startswith("MAIL FROM:"):
                mail_from = line.split(":", 1)[1].strip()
                self.reply("250 OK")
            elif upper.startswith("RCPT TO:"):
                rcpt.append(line.split(":", 1)[1].strip().strip("<>"))
                self.reply("250 OK")
            elif upper == "DATA":
                self.reply("354 End data with <CR><LF>.<CR><LF>")
                chunks = []
                while True:
                    part = self.rfile.readline()
                    if not part or part in (b".\r\n", b".\n"):
                        break
                    if part.startswith(b".."):
                        part = part[1:]
                    chunks.append(part)
                with messages_lock:
                    messages.append({"from": mail_from, "to": list(rcpt), "raw": b"".join(chunks)})
                mail_from, rcpt = None, []
                self.reply("250 OK queued")
            elif upper == "RSET":
                mail_from, rcpt = None, []
                self.reply("250 OK")
            elif upper == "NOOP":
                self.reply("250 OK")
            elif upper == "QUIT":
                self.reply("221 Bye")
                return
            else:
                self.reply("250 OK")


class SmtpServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


smtp = SmtpServer(("127.0.0.1", 0), SmtpHandler)
SMTP_PORT = smtp.server_address[1]
threading.Thread(target=smtp.serve_forever, daemon=True).start()

work = "/tmp/code-e2e"
shutil.rmtree(work, ignore_errors=True)
os.makedirs(work)
env = dict(
    os.environ,
    SENDWERK_ADDR=f"127.0.0.1:{PORT}",
    SENDWERK_STORAGE=f"{work}/c",
    SENDWERK_DB=f"{work}/db.redb",
    SENDWERK_AUTH_REQUIRED="0",
    SENDWERK_BASE_URL=BASE,
    SENDWERK_SMTP_HOST="127.0.0.1",
    SENDWERK_SMTP_PORT=str(SMTP_PORT),
    SENDWERK_SMTP_USER="u",
    SENDWERK_SMTP_PASS="p",
    SENDWERK_SMTP_FROM="sendwerk@sendwerk.example",
    SENDWERK_SMTP_FROM_NAME="Sendwerk",
)
log = open(f"{work}/log", "wb")
proc = subprocess.Popen([BIN], env=env, stdout=log, stderr=subprocess.STDOUT)
ok = []


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def opener(jar, redirect=False):
    handlers = [urllib.request.HTTPCookieProcessor(jar)]
    if not redirect:
        handlers.append(NoRedirect())
    return urllib.request.build_opener(*handlers)


def call(op, path, data=None, raw=None, ctype=None, method=None):
    body = raw
    if data is not None:
        body = urllib.parse.urlencode(data).encode()
        ctype = "application/x-www-form-urlencoded"
    req = urllib.request.Request(BASE + path, data=body, method=method or ("POST" if body else "GET"))
    if ctype:
        req.add_header("Content-Type", ctype)
    try:
        with op.open(req) as resp:
            return resp.status, resp.read(), {k.lower(): v for k, v in resp.headers.items()}
    except urllib.error.HTTPError as e:
        return e.code, e.read(), {k.lower(): v for k, v in e.headers.items()}


def check(name, cond, detail=""):
    print(f"  {'ok  ' if cond else 'FAIL'} {name}{' — ' + detail if detail else ''}")
    ok.append(bool(cond))


def wait_for_mail(count=1, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        with messages_lock:
            if len(messages) >= count:
                return messages[count - 1]
        time.sleep(0.1)
    return None


def parse_mail(message):
    parsed = email.message_from_bytes(message["raw"])
    subject = parsed.get("Subject", "")
    text = ""
    if parsed.is_multipart():
        for part in parsed.walk():
            if part.get_content_type() == "text/plain":
                payload = part.get_payload(decode=True) or b""
                text += payload.decode(part.get_content_charset() or "utf-8", "replace")
    else:
        payload = parsed.get_payload(decode=True) or b""
        text = payload.decode(parsed.get_content_charset() or "utf-8", "replace")
    return subject, text


def code_of(text):
    match = re.search(r"Zugangscode:\s*(\d{8})", text)
    return match.group(1) if match else None


anon_jar = http.cookiejar.CookieJar()
anon = opener(anon_jar)
strict = opener(anon_jar, redirect=False)
fresh = opener(http.cookiejar.CookieJar(), redirect=False)

try:
    for _ in range(100):
        try:
            call(anon, "/status")
            break
        except Exception:
            time.sleep(0.2)

    # 1. Transfer mit code_email: Mail geht an genau diese Adresse, Link nirgends.
    body = {
        "validity_days": 14,
        "max_downloads": 5,
        "code_email": RECIPIENT,
        "reference": REFERENCE,
        "description": "Patientin Erika Mustermann, Diagnose X",
        "lang": "de",
    }
    status, resp, _ = call(anon, "/rest/transfer", raw=json.dumps(body).encode(), ctype="application/json")
    check("Transfer mit code_email", status == 200, str(status))
    tid = json.loads(resp)["id"]
    entry = json.loads(
        call(anon, f"/rest/transfer/{tid}/file",
             raw=json.dumps({"name": FILE_NAME, "size": len(FILE_BODY)}).encode(),
             ctype="application/json")[1]
    )
    status, _, _ = call(anon, f"/rest/transfer/{tid}/file/{entry['file_id']}/chunk/0",
                        raw=FILE_BODY, ctype="application/octet-stream", method="PUT")
    check("Chunk angenommen", status == 204, str(status))
    status, resp, _ = call(anon, f"/rest/transfer/{tid}/complete", raw=b"{}", ctype="application/json")
    check("complete", status == 200, str(status))

    mail = wait_for_mail(1)
    check("Code-Mail angekommen", mail is not None)
    if mail is None:
        raise SystemExit(1)
    check("genau an die gebundene Adresse", mail["to"] == [RECIPIENT], str(mail["to"]))
    subject, text = parse_mail(mail)
    first_code = code_of(text)
    check("8-stelliger Code in der Mail", first_code is not None and len(first_code) == 8, str(first_code))
    check("neutraler Betreff mit Schadennummer", subject == f"Unterlagen {REFERENCE}", subject)
    check("Schadennummer im Text", REFERENCE in text)
    for forbidden in (FILE_NAME, "befund", "Erika", "Diagnose", f"/t/{tid}"):
        check(f"Mail verraet nichts: {forbidden}", forbidden not in subject and forbidden not in text)

    # 2. Ohne Code kein Zugriff, auch nicht mit dem (unbekannten) Link.
    status, page, _ = call(anon, f"/t/{tid}/")
    check("Seite verlangt Code", status == 401 and "Zugangscode" in page.decode(), str(status))
    status, _, _ = call(anon, f"/download/{tid}/{entry['file_id']}")
    check("Download ohne Code verweigert", status == 401, str(status))
    status, _, _ = call(anon, f"/t/{tid}/zip")
    check("ZIP ohne Code verweigert", status == 401, str(status))
    status, page, _ = call(anon, "/code")
    check("Code-Seite oeffentlich", status == 200 and "Zugangscode eingeben" in page.decode(), str(status))

    # 3. Falsche Adresse und falscher Code zaehlen nicht als Treffer.
    status, _, _ = call(fresh, "/code", {"email": "fremd@beispiel.example", "code": first_code})
    check("fremde Adresse abgelehnt", status == 401, str(status))
    for attempt in range(1, 6):
        status, _, _ = call(fresh, "/code", {"email": RECIPIENT, "code": "00000000"})
        check(f"Falscher Code {attempt}/5 abgelehnt", status == 401, str(status))
    status, _, _ = call(fresh, "/code", {"email": RECIPIENT, "code": first_code})
    check("richtiger Code nach 5 Fehlversuchen gesperrt", status == 401, str(status))

    # 4. Neuen Code anfordern (60-Sekunden-Bremse abwarten), alter Code gilt nicht mehr.
    time.sleep(61)
    status, _, headers = call(fresh, "/code/resend", {"email": RECIPIENT})
    check("neuer Code angefordert", status == 303 and "sent=1" in headers.get("location", ""), str(status))
    mail2 = wait_for_mail(2)
    check("zweite Code-Mail angekommen", mail2 is not None)
    subject2, text2 = parse_mail(mail2) if mail2 else ("", "")
    second_code = code_of(text2)
    check("neuer Code ist anders", second_code is not None and second_code != first_code, str(second_code))
    status, _, _ = call(fresh, "/code", {"email": RECIPIENT, "code": first_code})
    check("alter Code gilt nicht mehr", status == 401, str(status))
    status, _, headers = call(strict, "/code", {"email": RECIPIENT, "code": second_code})
    check("neuer Code oeffnet", status == 303 and headers.get("location", "").startswith(f"/t/{tid}/"), str(status))
    check("Share-Cookie gesetzt", any(c.name == "sendwerk_share" for c in anon_jar), str([c.name for c in anon_jar]))

    # 5. Mit Cookie: Seite, Download byte-gleich, Einmalgebrauch des Codes.
    status, page, _ = call(anon, f"/t/{tid}/")
    page_text = page.decode()
    check("Seite nach Code offen", status == 200 and FILE_NAME in page_text, str(status))
    check("Beschreibung sichtbar", "Erika Mustermann" in page_text)
    status, data, _ = call(anon, f"/download/{tid}/{entry['file_id']}")
    check("Download byte-gleich", status == 200 and data == FILE_BODY, f"{status} {len(data)} B")
    status, _, _ = call(fresh, "/code", {"email": RECIPIENT, "code": second_code})
    check("Code ist einmal verwendbar", status == 401, str(status))
    status, _, _ = call(fresh, f"/download/{tid}/{entry['file_id']}")
    check("fremder Client bleibt draussen", status == 401, str(status))

    # 6. Ein normaler Transfer bleibt unberuehrt.
    plain = json.loads(call(anon, "/rest/transfer", raw=json.dumps({"validity_days": 1}).encode(),
                            ctype="application/json")[1])
    pfile = json.loads(call(anon, f"/rest/transfer/{plain['id']}/file",
                            raw=json.dumps({"name": "offen.txt", "size": 4}).encode(),
                            ctype="application/json")[1])
    call(anon, f"/rest/transfer/{plain['id']}/file/{pfile['file_id']}/chunk/0",
         raw=b"hallo", ctype="application/octet-stream", method="PUT")
    call(anon, f"/rest/transfer/{plain['id']}/complete", raw=b"{}", ctype="application/json")
    status, page, _ = call(anon, f"/t/{plain['id']}/")
    check("Normaler Transfer ohne Code offen", status == 200 and "offen.txt" in page.decode(), str(status))
finally:
    proc.terminate()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        proc.kill()
    smtp.shutdown()
    smtp.server_close()

print(f"\n{sum(ok)}/{len(ok)} ok")
sys.exit(0 if all(ok) else 1)
