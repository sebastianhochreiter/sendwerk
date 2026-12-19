#!/usr/bin/env python3
"""Tiny contract mock for the Sendwerk REST API (stdlib only).

It mirrors the subset the Outlook add-in uses, as documented in
crates/sendwerk-api/openapi.json and the real handlers in
crates/sendwerk-api/src/lib.rs (view(), add_file(), put_chunk(), complete()):

  POST /rest/transfer                                -> TransferView (with id)
  POST /rest/transfer/{id}/file                      -> {file_id, chunk_size, chunks}
  PUT  /rest/transfer/{id}/file/{file_id}/chunk/{i}  -> 204
  POST /rest/transfer/{id}/complete {sha256:{...}}   -> TransferView
  GET  /status

Differences from the real server, on purpose for local testing:
  * "Authorization: Bearer <key>" is required and checked (the real v0.9.4 tree
    authenticates with a session cookie or access code instead);
  * CORS is enabled for every origin so the task pane served from another port
    can talk to it;
  * storage is in memory.

Usage: python3 tests/mock_server.py [--port 8787] [--key test-key] [--chunk-size 1048576]
Debug: GET /_debug/state returns counters used by the automated UI check.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import secrets
import threading
import time
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()
TRANSFERS: dict[str, dict] = {}
STATS = {"active_puts": 0, "max_active_puts": 0, "total_puts": 0, "total_put_bytes": 0, "requests": 0}


class Config:
    key = "test-key"
    chunk_size = 1024 * 1024
    base_url = "http://127.0.0.1:8787"
    put_delay = 0.0  # seconds per chunk PUT, lets a test observe parallel workers


def view(t: dict) -> dict:
    files = []
    for f in t["files"]:
        files.append({
            "id": f["file_id"],
            "file_id": f["file_id"],
            "name": f["name"],
            "size": f["size"],
            "chunk_size": f["chunk_size"],
            "chunks": f["chunks"],
            "missing": [i for i in range(f["chunks"]) if i not in f["chunks_received"]],
            "sha256": f.get("sha256"),
        })
    return {
        "id": t["id"],
        "state": t["state"],
        "expires_at": t["expires_at"],
        "validity_days": t["validity_days"],
        "max_downloads": t.get("max_downloads", 0),
        "downloads": 0,
        "files": files,
    }


def chunk_len(f: dict, index: int) -> int:
    if index < 0 or index >= f["chunks"]:
        return -1
    start = index * f["chunk_size"]
    return min(f["chunk_size"], f["size"] - start)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "SendwerkMock/0.1"

    def log_message(self, format, *args):  # keep the test output readable
        pass

    # ------------------------------------------------------------ plumbing
    def cors(self):
        origin = self.headers.get("Origin") or "*"
        self.send_header("Access-Control-Allow-Origin", origin)
        self.send_header("Vary", "Origin")
        self.send_header("Access-Control-Allow-Headers", "Authorization, Content-Type, Accept")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, PUT, DELETE, OPTIONS")
        self.send_header("Access-Control-Max-Age", "600")

    def reply(self, status: int, payload=None, content_type="application/json"):
        body = b""
        if payload is not None:
            body = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
        self.send_response(status)
        self.cors()
        if payload is not None:
            self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if body and self.command != "HEAD":
            self.wfile.write(body)

    def error(self, status: int, code: str, message: str):
        self.reply(status, {"error": code, "message": message})

    def body(self) -> bytes:
        # Read at most once per request; the body must be drained even when the
        # request is refused, or a keep-alive connection would desync.
        if getattr(self, "_raw_body", None) is None:
            length = int(self.headers.get("Content-Length") or 0)
            self._raw_body = self.rfile.read(length) if length else b""
        raw = self._raw_body
        return raw if raw is not None else b""

    def json_body(self):
        raw = self.body()
        if not raw:
            return {}
        return json.loads(raw.decode("utf-8"))

    def authorized(self) -> bool:
        return self.headers.get("Authorization") == "Bearer " + Config.key

    # -------------------------------------------------------------- methods
    def do_OPTIONS(self):
        self._raw_body = None
        self.send_response(204)
        self.cors()
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self):
        self._raw_body = None
        with LOCK:
            STATS["requests"] += 1
        if self.path == "/status":
            self.reply(200, {"status": "ok", "version": "0.9.4-mock", "transfers": len(TRANSFERS), "time": now_iso()})
            return
        if self.path == "/_debug/state":
            with LOCK:
                out = {"stats": dict(STATS), "transfers": []}
                for t in TRANSFERS.values():
                    out["transfers"].append({
                        "id": t["id"], "state": t["state"], "validity_days": t["validity_days"],
                        "recipients": t["recipients"], "description": t["description"],
                        "files": [{
                            "file_id": f["file_id"], "name": f["name"], "size": f["size"],
                            "chunk_size": f["chunk_size"], "chunks": f["chunks"],
                            "received": sorted(f["chunks_received"]),
                            "sha256": f.get("sha256"), "declared_sha256": f.get("declared_sha256"),
                        } for f in t["files"]],
                    })
            self.reply(200, out)
            return
        m = re.fullmatch(r"/rest/transfer/([^/]+)", self.path)
        if m:
            with LOCK:
                t = TRANSFERS.get(m.group(1))
            if not t:
                self.error(404, "not_found", "No such transfer")
            else:
                self.reply(200, view(t))
            return
        self.error(404, "not_found", "Unknown path")

    def do_POST(self):
        self._raw_body = None
        self.body()  # always drain, also for 401/404 answers (keep-alive)
        with LOCK:
            STATS["requests"] += 1
        if not self.path.startswith("/rest/"):
            self.error(404, "not_found", "Unknown path")
            return
        if not self.authorized():
            self.error(401, "unauthorized", "Missing or wrong bearer token")
            return
        if self.path == "/rest/transfer":
            self.create_transfer()
            return
        m = re.fullmatch(r"/rest/transfer/([^/]+)/file", self.path)
        if m:
            self.add_file(m.group(1))
            return
        m = re.fullmatch(r"/rest/transfer/([^/]+)/complete", self.path)
        if m:
            self.complete(m.group(1))
            return
        self.error(404, "not_found", "Unknown path")

    def do_PUT(self):
        self._raw_body = None
        data = self.body()  # drain before any refusal
        with LOCK:
            STATS["requests"] += 1
            STATS["active_puts"] += 1
            STATS["max_active_puts"] = max(STATS["max_active_puts"], STATS["active_puts"])
        try:
            if not self.authorized():
                self.error(401, "unauthorized", "Missing or wrong bearer token")
                return
            m = re.fullmatch(r"/rest/transfer/([^/]+)/file/([^/]+)/chunk/(\d+)", self.path)
            if not m:
                self.error(404, "not_found", "Unknown path")
                return
            tid, fid, index = m.group(1), m.group(2), int(m.group(3))
            if Config.put_delay > 0:
                time.sleep(Config.put_delay)
            with LOCK:
                t = TRANSFERS.get(tid)
                f = next((x for x in t["files"] if x["file_id"] == fid), None) if t else None
                if not t or not f:
                    self.error(404, "file_not_found", "No such transfer or file")
                    return
                if t["state"] != "uploading":
                    self.error(409, "not_uploading", "The transfer is no longer uploading")
                    return
                expected = chunk_len(f, index)
                if expected < 0:
                    self.error(400, "chunk_not_in_file", "Chunk index outside the grid")
                    return
                if len(data) != expected:
                    self.error(400, "chunk_length", f"Chunk {index} must be {expected} bytes, got {len(data)}")
                    return
                f["chunks_received"][index] = data
                STATS["total_puts"] += 1
                STATS["total_put_bytes"] += len(data)
            self.reply(204)
        finally:
            with LOCK:
                STATS["active_puts"] -= 1

    # -------------------------------------------------------------- handlers
    def create_transfer(self):
        try:
            body = self.json_body()
        except ValueError:
            self.error(400, "bad_request", "Body is not valid JSON")
            return
        days = body.get("validity_days", 7)
        if not isinstance(days, int) or isinstance(days, bool) or not 1 <= days <= 90:
            self.error(422, "bad_request", "validity_days must be between 1 and 90")
            return
        recipients = body.get("recipients") or []
        if not isinstance(recipients, list) or any(not isinstance(r, str) or "@" not in r for r in recipients):
            self.error(422, "bad_request", "recipients must be a list of email addresses")
            return
        description = body.get("description") or ""
        if not isinstance(description, str) or len(description) > 400:
            self.error(422, "bad_request", "description must be at most 400 characters")
            return
        if body.get("encrypted") or body.get("password") or body.get("code_email"):
            self.error(422, "bad_request", "This mock only covers the plain path")
            return
        with LOCK:
            tid = "t" + secrets.token_hex(8)
            t = {
                "id": tid, "state": "uploading", "validity_days": days, "recipients": recipients,
                "description": description, "files": [],
                "expires_at": (datetime.now(timezone.utc) + timedelta(days=days)).strftime("%Y-%m-%dT%H:%M:%SZ"),
            }
            TRANSFERS[tid] = t
            payload = view(t)
        self.reply(200, payload)

    def add_file(self, tid):
        try:
            body = self.json_body()
        except ValueError:
            self.error(400, "bad_request", "Body is not valid JSON")
            return
        name = str(body.get("name") or "").strip().replace("\\", "/")
        size = body.get("size")
        parts = [p for p in name.split("/") if p not in ("", ".")]
        if not parts or ".." in parts or len(name) > 255 or any(ord(c) < 32 for c in name):
            self.error(400, "bad_request", "the file name is not usable")
            return
        if not isinstance(size, int) or isinstance(size, bool) or size < 0:
            self.error(400, "bad_request", "size must be a non-negative integer")
            return
        chunk_size = body.get("chunk_size") or Config.chunk_size
        if not isinstance(chunk_size, int) or chunk_size <= 0:
            self.error(400, "bad_request", "the chunk size is not usable")
            return
        chunks = math.ceil(size / chunk_size) if size > 0 else 0
        if chunks > 100000:
            self.error(400, "bad_request", "the chunk size is too small for this file")
            return
        with LOCK:
            t = TRANSFERS.get(tid)
            if not t:
                self.error(404, "not_found", "No such transfer")
                return
            if t["state"] != "uploading":
                self.error(409, "not_uploading", "The transfer already left the uploading state")
                return
            fid = "f" + secrets.token_hex(6)
            t["files"].append({
                "file_id": fid, "name": "/".join(parts), "size": size, "chunk_size": chunk_size,
                "chunks": chunks, "chunks_received": {}, "sha256": None, "declared_sha256": None,
            })
        self.reply(200, {"file_id": fid, "chunk_size": chunk_size, "chunks": chunks})

    def complete(self, tid):
        try:
            body = self.json_body()
        except ValueError:
            self.error(400, "bad_request", "the complete body is not valid JSON")
            return
        wanted = body.get("sha256") or {}
        if not isinstance(wanted, dict):
            self.error(400, "bad_request", "sha256 must be an object")
            return
        with LOCK:
            t = TRANSFERS.get(tid)
            if not t:
                self.error(404, "not_found", "No such transfer")
                return
            if t["state"] != "uploading":
                self.error(409, "not_uploading", "The transfer is not uploading")
                return
            pending = {}
            for f in t["files"]:
                missing = [i for i in range(f["chunks"]) if i not in f["chunks_received"]]
                if missing:
                    pending[f["file_id"]] = missing
            if pending:
                self.error(409, "incomplete", "Chunks are missing")
                return
            known = {f["file_id"] for f in t["files"]}
            if any(k not in known for k in wanted):
                self.error(400, "bad_request", "the sha256 map names a file that is not in this transfer")
                return
            for f in t["files"]:
                digest = hashlib.sha256()
                for i in range(f["chunks"]):
                    digest.update(f["chunks_received"][i])
                actual = digest.hexdigest()
                want = wanted.get(f["file_id"])
                if want is not None:
                    if not isinstance(want, str) or len(want) != 64 or any(c not in "0123456789abcdefABCDEF" for c in want):
                        self.error(400, "bad_request", "the sha256 value is not a hex digest")
                        return
                    if want.lower() != actual:
                        t["state"] = "closed"
                        self.error(422, "digest_mismatch", f"The uploaded bytes of {f['name']} did not match the expected SHA-256")
                        return
                    f["declared_sha256"] = want.lower()
                f["sha256"] = actual
            t["state"] = "available"
            payload = view(t)
        self.reply(200, payload)


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--key", default="test-key")
    parser.add_argument("--chunk-size", type=int, default=1024 * 1024)
    parser.add_argument("--put-delay", type=float, default=0.0)
    args = parser.parse_args()
    Config.key = args.key
    Config.chunk_size = args.chunk_size
    Config.put_delay = args.put_delay
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"sendwerk mock on http://127.0.0.1:{args.port} (key {Config.key!r}, chunk_size {Config.chunk_size}, put_delay {Config.put_delay}s)", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
