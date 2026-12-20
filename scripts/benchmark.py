#!/usr/bin/env python3
"""Reproducible Sendwerk upload/download benchmark.

Standard library only. Measures chunked upload with N parallel PUT workers and
download of the same file with N concurrent GET streams against a Sendwerk
instance, verifies SHA-256 end to end, and records client/server peak RSS where
the environment allows it. See scripts/benchmark-README.md for the methodology.

Example:
  python3 scripts/benchmark.py \
      --base https://files.sendwerk.eu --api-key "$SENDWERK_ACCESS_CODE" \
      --size-mb 100 --parallel 1,3,8 --out result.json
"""

import argparse
import concurrent.futures
import hashlib
import http.client
import json
import os
import platform
import random
import re
import ssl
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone

try:
    from zoneinfo import ZoneInfo
except ImportError:  # pragma: no cover - very old Python
    ZoneInfo = None

MIB = 1024 * 1024
SCHEMA_VERSION = 1
DEFAULT_SEED = 20261219
USER_AGENT = "sendwerk-benchmark/1"


def now_vienna():
    """Return (iso_date, iso_utc, tz_label) for Europe/Vienna."""
    utc_now = datetime.now(timezone.utc)
    if ZoneInfo is not None:
        try:
            local = utc_now.astimezone(ZoneInfo("Europe/Vienna"))
            return local.isoformat(), utc_now.isoformat(), "Europe/Vienna"
        except Exception:
            pass
    # Fallback: CET/CEST without tzdata is not reliably derivable; use UTC+1.
    local = utc_now.astimezone(timezone(timedelta(hours=1)))
    return local.isoformat(), utc_now.isoformat(), "UTC+01:00 (zoneinfo unavailable)"


def log(message):
    print(message, file=sys.stderr, flush=True)


class ApiError(RuntimeError):
    pass


class SendwerkClient:
    def __init__(self, base, api_key=None, access_code=None, insecure=False, timeout=120):
        self.base = base.rstrip("/")
        self.timeout = timeout
        self.headers = {"User-Agent": USER_AGENT, "Accept": "application/json"}
        self.cookie = None
        if api_key:
            # The documented access-code header from openapi.json.
            self.headers["Authorization"] = f"Bearer {api_key}"
        context = None
        if self.base.startswith("https://"):
            context = ssl.create_default_context()
            if insecure:
                context.check_hostname = False
                context.verify_mode = ssl.CERT_NONE
        self.context = context
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=context) if context else urllib.request.HTTPHandler()
        )
        if access_code:
            self._login_with_access_code(access_code)

    def _login_with_access_code(self, code):
        parsed = urllib.parse.urlsplit(self.base)
        prefix = parsed.path.rstrip("/")
        path = prefix + "/access"
        body = urllib.parse.urlencode({"code": code}).encode("ascii")
        headers = {
            "User-Agent": USER_AGENT,
            "Content-Type": "application/x-www-form-urlencoded",
            "Content-Length": str(len(body)),
        }
        if parsed.scheme == "https":
            conn = http.client.HTTPSConnection(
                parsed.hostname, parsed.port or 443, timeout=self.timeout, context=self.context
            )
        else:
            conn = http.client.HTTPConnection(parsed.hostname, parsed.port or 80, timeout=self.timeout)
        try:
            conn.request("POST", path, body=body, headers=headers)
            response = conn.getresponse()
            raw_headers = response.getheaders()
            response.read()
            status = response.status
        finally:
            conn.close()
        if status == 401:
            raise ApiError("access code rejected by POST /access (401)")
        if status >= 400:
            raise ApiError("POST /access answered HTTP %d" % status)
        cookies = []
        for name, value in raw_headers:
            if name.lower() == "set-cookie" and value.split("=", 1)[0].strip() == "sendwerk_access":
                cookies.append(value.split(";", 1)[0].strip())
        if not cookies:
            raise ApiError(
                "POST /access answered HTTP %d without a sendwerk_access cookie; "
                "is the instance actually configured with an access code?" % status
            )
        self.cookie = "; ".join(cookies)

    def _headers(self, extra=None):
        headers = dict(self.headers)
        if self.cookie:
            headers["Cookie"] = self.cookie
        if extra:
            headers.update(extra)
        return headers

    def request(self, method, path, body=None, content_type=None, timeout=None):
        url = self.base + path
        data = None
        headers = self._headers()
        if body is not None:
            if isinstance(body, (bytes, bytearray)):
                data = bytes(body)
            else:
                data = json.dumps(body).encode("utf-8")
                headers.setdefault("Content-Type", "application/json")
        if content_type:
            headers["Content-Type"] = content_type
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self.opener.open(req, timeout=timeout or self.timeout) as reply:
                payload = reply.read()
                if not payload:
                    return None
                try:
                    return json.loads(payload.decode("utf-8"))
                except (ValueError, UnicodeDecodeError):
                    return payload
        except urllib.error.HTTPError as error:
            detail = error.read()[:500].decode("utf-8", "replace")
            raise ApiError("%s %s answered HTTP %d: %s" % (method, path, error.code, detail)) from error
        except urllib.error.URLError as error:
            raise ApiError("%s %s failed: %s" % (method, path, error.reason)) from error

    def request_raw(self, method, path, body=None, content_type=None, timeout=None):
        """Like request() but returns (status, headers, payload) and raises on HTTP errors."""
        url = self.base + path
        data = None
        headers = self._headers()
        if body is not None:
            if isinstance(body, (bytes, bytearray)):
                data = bytes(body)
            else:
                data = json.dumps(body).encode("utf-8")
                headers.setdefault("Content-Type", "application/json")
        if content_type:
            headers["Content-Type"] = content_type
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self.opener.open(req, timeout=timeout or self.timeout) as reply:
                return reply.status, reply.headers, reply.read()
        except urllib.error.HTTPError as error:
            detail = error.read()[:500].decode("utf-8", "replace")
            raise ApiError("%s %s answered HTTP %d: %s" % (method, path, error.code, detail)) from error
        except urllib.error.URLError as error:
            raise ApiError("%s %s failed: %s" % (method, path, error.reason)) from error


def parse_parallel(value):
    parts = [p.strip() for p in value.split(",") if p.strip()]
    if not parts:
        raise argparse.ArgumentTypeError("expected a comma separated list such as 1,3,8")
    values = []
    for part in parts:
        try:
            number = int(part)
        except ValueError as exc:
            raise argparse.ArgumentTypeError("not an integer: %r" % part) from exc
        if number < 1:
            raise argparse.ArgumentTypeError("parallelism must be >= 1, got %d" % number)
        if number not in values:
            values.append(number)
    return values


def client_peak_rss_kib():
    try:
        import resource

        # Linux: ru_maxrss is KiB. macOS reports bytes, but the harness targets Linux.
        return int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    except Exception:
        return None


def parse_kib_from_text(text):
    """Extract a KiB-ish number from a metrics command output."""
    patterns = [
        (r"VmHWM:\s*(\d+)\s*kB", 1),
        (r"VmRSS:\s*(\d+)\s*kB", 1),
        (r"rss_kib\D*(\d+)", 1),
        (r"rss_mb\D*([\d.]+)", 1024),
        (r"(\d+)\s*kB", 1),
        (r"(\d+)\s*KiB", 1),
        (r"(\d+)\s*MiB", 1024),
    ]
    for pattern, multiplier in patterns:
        match = re.search(pattern, text, re.IGNORECASE)
        if match:
            return int(float(match.group(1)) * multiplier)
    match = re.search(r"(\d+)", text)
    if match:
        return int(match.group(1))
    return None


class MetricsCollector:
    def __init__(self, pid=None, metrics_cmd=None, rss_url=None, timeout=10):
        self.pid = pid
        self.metrics_cmd = metrics_cmd
        self.rss_url = rss_url
        self.timeout = timeout
        self.notes = []

    def _from_pid(self, pid):
        try:
            with open("/proc/%d/status" % pid, "r", encoding="utf-8") as handle:
                text = handle.read()
        except OSError as error:
            return {"source": "proc-pid", "pid": pid, "peak_rss_kib": None, "error": str(error)}
        def field(name):
            match = re.search(r"^%s:\s*(\d+)\s*kB" % re.escape(name), text, re.MULTILINE)
            return int(match.group(1)) if match else None
        hwm = field("VmHWM")
        rss = field("VmRSS")
        return {
            "source": "proc-pid",
            "pid": pid,
            "peak_rss_kib": hwm if hwm is not None else rss,
            "vm_hwm_kib": hwm,
            "vm_rss_kib": rss,
        }

    def collect(self, phase):
        clients = client_peak_rss_kib()
        server = None
        if self.metrics_cmd:
            try:
                completed = subprocess.run(
                    self.metrics_cmd, shell=True, capture_output=True, text=True, timeout=self.timeout
                )
                output = (completed.stdout or "") + "\n" + (completed.stderr or "")
                server = {
                    "source": "metrics-cmd",
                    "command": self.metrics_cmd,
                    "exit_code": completed.returncode,
                    "peak_rss_kib": parse_kib_from_text(output),
                    "raw": output.strip()[:400],
                }
            except Exception as error:
                server = {"source": "metrics-cmd", "command": self.metrics_cmd, "peak_rss_kib": None, "error": str(error)}
        elif self.rss_url:
            try:
                req = urllib.request.Request(self.rss_url, headers={"User-Agent": USER_AGENT})
                with urllib.request.urlopen(req, timeout=self.timeout) as reply:
                    payload = reply.read()
                try:
                    data = json.loads(payload.decode("utf-8"))
                except ValueError:
                    data = None
                kib = None
                if isinstance(data, dict):
                    for key, scale in (
                        ("rss_bytes", 1 / 1024.0),
                        ("rss_kib", 1.0),
                        ("rss_kb", 1.0),
                        ("rss_mb", 1024.0),
                        ("vm_rss_kib", 1.0),
                        ("vm_hwm_kib", 1.0),
                        ("memory_kib", 1.0),
                        ("memory_mb", 1024.0),
                        ("rss", 1.0),
                    ):
                        value = data.get(key)
                        if isinstance(value, (int, float)):
                            kib = int(value * scale)
                            break
                if kib is None:
                    self.notes.append(
                        "--rss-url answered but exposed no rss/rss_kib/rss_bytes field; "
                        "Sendwerk's /status does not report memory, use --pid or --metrics-cmd"
                    )
                server = {"source": "rss-url", "url": self.rss_url, "peak_rss_kib": kib, "json_keys": sorted(data.keys()) if isinstance(data, dict) else None}
            except Exception as error:
                server = {"source": "rss-url", "url": self.rss_url, "peak_rss_kib": None, "error": str(error)}
        elif self.pid:
            server = self._from_pid(self.pid)
        else:
            server = {"source": None, "peak_rss_kib": None,
                      "note": "no --pid, --metrics-cmd or --rss-url; only client RSS recorded"}
        return {
            "phase": phase,
            "client_peak_rss_kib": clients,
            "server": server,
        }


def make_chunk_source(size_bytes, chunk_size, seed):
    """Deterministic chunk bytes and whole-file SHA-256 without holding the file."""
    base = random.Random(seed).randbytes(chunk_size)
    chunk_count = (size_bytes + chunk_size - 1) // chunk_size
    lengths = []
    for index in range(chunk_count):
        offset = index * chunk_size
        length = min(chunk_size, size_bytes - offset)
        lengths.append(length)

    def chunk_bytes(index):
        length = lengths[index]
        header = index.to_bytes(8, "little")
        if length <= len(header):
            return header[:length]
        return (header + base[len(header):])[:length]

    digest = hashlib.sha256()
    for index in range(chunk_count):
        digest.update(chunk_bytes(index))
    return chunk_bytes, lengths, digest.hexdigest()


def upload_chunks(client, transfer_id, file_id, chunk_bytes, lengths, parallel,
                  attempts=3, timeout=120):
    chunk_count = len(lengths)
    errors = []
    retries = 0
    done = 0
    lock = threading.Lock()
    next_index = 0
    base_path = "/rest/transfer/%s/file/%s/chunk/" % (transfer_id, file_id)

    def take_index():
        nonlocal next_index
        with lock:
            if next_index >= chunk_count:
                return None
            index = next_index
            next_index += 1
            return index

    def put_one(index):
        nonlocal retries, done
        data = chunk_bytes(index)
        path = base_path + str(index)
        last_error = ApiError("PUT %s was not attempted" % path)
        for attempt in range(attempts):
            try:
                status, _headers, _payload = client.request_raw(
                    "PUT", path, body=data, content_type="application/octet-stream", timeout=timeout
                )
                if status not in (200, 201, 204):
                    raise ApiError("PUT %s answered HTTP %d" % (path, status))
                with lock:
                    done += 1
                return
            except ApiError as error:
                message = str(error)
                last_error = error
                match = re.search(r"HTTP (\d+)", message)
                code = int(match.group(1)) if match else None
                # Do not retry deterministic client errors.
                if code is not None and 400 <= code < 500 and code not in (408, 409, 425, 429):
                    break
                if attempt + 1 < attempts:
                    with lock:
                        retries += 1
                    time.sleep(0.2 * (2 ** attempt))
        with lock:
            errors.append(str(last_error))
        raise last_error

    def worker():
        while True:
            index = take_index()
            if index is None:
                return
            put_one(index)

    start = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=parallel) as pool:
        futures = [pool.submit(worker) for _ in range(min(parallel, max(1, chunk_count)))]
        for future in futures:
            future.result()
    elapsed = time.perf_counter() - start
    if errors:
        raise ApiError("upload failed: " + "; ".join(errors[:3]))
    return {"wall_s": elapsed, "retries": retries, "chunks_sent": done}


def download_stream(client, transfer_id, file_id, expected_sha, chunk_read=256 * 1024):
    path = "/download/%s/%s" % (transfer_id, file_id)
    digest = hashlib.sha256()
    total = 0
    req = urllib.request.Request(client.base + path, headers=client._headers(), method="GET")
    try:
        with client.opener.open(req, timeout=client.timeout) as reply:
            header_sha = reply.headers.get("X-Sendwerk-SHA256")
            while True:
                block = reply.read(chunk_read)
                if not block:
                    break
                total += len(block)
                digest.update(block)
    except urllib.error.HTTPError as error:
        detail = error.read()[:300].decode("utf-8", "replace")
        raise ApiError("GET %s answered HTTP %d: %s" % (path, error.code, detail)) from error
    except urllib.error.URLError as error:
        raise ApiError("GET %s failed: %s" % (path, error.reason)) from error
    actual = digest.hexdigest()
    if expected_sha and actual != expected_sha:
        raise ApiError("download checksum mismatch: got %s expected %s" % (actual, expected_sha))
    if header_sha and expected_sha and header_sha.lower() != expected_sha:
        raise ApiError("X-Sendwerk-SHA256 header mismatch: %s vs %s" % (header_sha, expected_sha))
    return total, actual


def download_phase(client, transfer_id, file_id, expected_sha, clients_parallel, timeout=600):
    client.timeout = max(client.timeout, timeout)

    def one(_index):
        return download_stream(client, transfer_id, file_id, expected_sha)

    start = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=clients_parallel) as pool:
        results = list(pool.map(one, range(clients_parallel)))
    elapsed = time.perf_counter() - start
    total_bytes = sum(item[0] for item in results)
    digests = sorted({item[1] for item in results})
    return {
        "wall_s": elapsed,
        "clients": clients_parallel,
        "bytes": total_bytes,
        "verified": digests == [expected_sha],
        "sha256_actual": digests,
    }


def mbps(bytes_count, seconds):
    if seconds <= 0:
        return None
    return round(bytes_count / MIB / seconds, 2)


def run_one(client, size_bytes, parallel, chunk_size_override, seed, attempts, timeout,
            metrics, index):
    log("[%d] transfer: size=%.2f MiB parallel=%d" % (index, size_bytes / MIB, parallel))
    transfer = client.request("POST", "/rest/transfer", body={
        "validity_days": 1,
        "max_downloads": 0,
        "description": "sendwerk benchmark %.2f MiB" % (size_bytes / MIB),
    })
    if not isinstance(transfer, dict) or "id" not in transfer:
        raise ApiError("POST /rest/transfer did not return a transfer id: %r" % (transfer,))
    transfer_id = transfer["id"]
    try:
        file_body = {"name": "sendwerk-bench-%d.bin" % index, "size": size_bytes}
        if chunk_size_override:
            file_body["chunk_size"] = chunk_size_override
        item = client.request("POST", "/rest/transfer/%s/file" % transfer_id, body=file_body)
        if not isinstance(item, dict) or "file_id" not in item:
            raise ApiError("POST /rest/transfer/{id}/file returned no file_id: %r" % (item,))
        file_id = item["file_id"]
        chunk_size = int(item.get("chunk_size") or chunk_size_override or 5 * MIB)
        chunk_count = int(item.get("chunks") or ((size_bytes + chunk_size - 1) // chunk_size))

        chunk_bytes, lengths, sha256 = make_chunk_source(size_bytes, chunk_size, seed)
        if len(lengths) != chunk_count:
            raise ApiError("chunk grid mismatch: server says %d chunks, client computed %d"
                           % (chunk_count, len(lengths)))

        upload = upload_chunks(client, transfer_id, file_id, chunk_bytes, lengths, parallel,
                               attempts=attempts, timeout=timeout)
        upload_metrics = metrics.collect("upload")
        log("[%d] upload: %.3f s, %.1f MiB/s (%d chunks, %d retries)"
            % (index, upload["wall_s"], mbps(size_bytes, upload["wall_s"]), chunk_count,
               upload["retries"]))

        complete_start = time.perf_counter()
        completed = client.request("POST", "/rest/transfer/%s/complete" % transfer_id,
                                   body={"sha256": {file_id: sha256}})
        complete_s = time.perf_counter() - complete_start
        complete_metrics = metrics.collect("complete")
        state = completed.get("state") if isinstance(completed, dict) else None
        if state and state != "available":
            raise ApiError("transfer state after complete is %r" % (state,))
        log("[%d] complete: %.3f s, state=%s" % (index, complete_s, state))

        download = download_phase(client, transfer_id, file_id, sha256, parallel, timeout=timeout)
        download_metrics = metrics.collect("download")
        log("[%d] download: %.3f s, %.1f MiB/s aggregate (%d clients), verified=%s"
            % (index, download["wall_s"], mbps(download["bytes"], download["wall_s"]),
               download["clients"], download["verified"]))

        total_bytes = size_bytes
        result = {
            "parallel": parallel,
            "transfer_id": transfer_id,
            "file_id": file_id,
            "file_name": file_body["name"],
            "size_bytes": size_bytes,
            "chunk_size_bytes": chunk_size,
            "chunks": chunk_count,
            "sha256": sha256,
            "upload": {
                "wall_s": round(upload["wall_s"], 6),
                "mb_per_s": mbps(total_bytes, upload["wall_s"]),
                "chunks_sent": upload["chunks_sent"],
                "retries": upload["retries"],
                "complete_s": round(complete_s, 6),
                "transfer_state": state,
                "metrics": upload_metrics,
                "complete_metrics": complete_metrics,
            },
            "download": {
                "wall_s": round(download["wall_s"], 6),
                "mb_per_s": mbps(download["bytes"], download["wall_s"]),
                "mb_per_s_per_client": mbps(size_bytes, download["wall_s"]),
                "clients": download["clients"],
                "total_bytes": download["bytes"],
                "verified": download["verified"],
                "sha256_actual": download["sha256_actual"],
                "metrics": download_metrics,
            },
        }
        # Clean up so repeated runs do not accumulate transfer state.
        try:
            status, _headers, _payload = client.request_raw("DELETE", "/rest/transfer/%s" % transfer_id)
            result["cleanup"] = {"deleted": status in (200, 204), "status": status}
        except ApiError as error:
            result["cleanup"] = {"deleted": False, "error": str(error)}
        return result
    finally:
        # Best effort if an exception escaped before the explicit cleanup.
        pass


def print_comparison(url, parallel_values, size_mb, chunk_bytes, test_file):
    base = url.rstrip("/")
    print("Comparison commands for a FileSender instance: %s" % base)
    print("")
    print("This mode prints commands only. It does not run them and does not")
    print("invent numbers. Run them on the same host/network and with the same")
    print("file size, chunk size and parallelism as the Sendwerk run.")
    print("")
    print("Prepare one deterministic test file of %.2f MiB (bytes %d):" % (size_mb, chunk_bytes))
    print("  python3 - <<'PY'")
    print("  import random")
    print("  size = %d" % chunk_bytes)
    print("  chunk = %d" % (5 * MIB))
    print("  base = random.Random(%d).randbytes(chunk)" % DEFAULT_SEED)
    print("  with open(%r, 'wb') as out:" % test_file)
    print("      left = size")
    print("      index = 0")
    print("      while left > 0:")
    print("          n = min(chunk, left)")
    print("          out.write((index.to_bytes(8, 'little') + base[8:])[:n])")
    print("          left -= n")
    print("          index += 1")
    print("  PY")
    print("")
    print("Official FileSender client (scripts/client/filesender.py from the")
    print("FileSender release; see --help for its options):")
    print("  export FS_BASE='%s/rest.php'" % base)
    print("  export FS_USER='<username>'")
    print("  export FS_KEY='<api-key>'")
    print("  export FS_TO='<recipient@example.org>'")
    print("  export FS_FROM='<from@example.org>'")
    print("  export TESTFILE='%s'" % test_file)
    print("")
    print("Upload matrix (repeat per --parallel value):")
    for p in parallel_values:
        print("")
        print("  # parallel=%d (TeraSender-style chunk parallelism via --threads)" % p)
        print("  /usr/bin/time -v python3 filesender.py \\")
        print("      -b \"$FS_BASE\" -u \"$FS_USER\" -a \"$FS_KEY\" \\")
        print("      -f \"$FS_FROM\" -r \"$FS_TO\" \\")
        print("      --threads %d --retries 3 --timeout 120 -p \\" % p)
        print("      \"$TESTFILE\"")
    print("")
    print("Download matrix (the official client has no download command; use the")
    print("download link/token from the upload result; repeat the single-stream")
    print("command P times concurrently with xargs -P P):")
    for p in parallel_values:
        print("")
        print("  # parallel=%d concurrent full-file downloads" % p)
        print("  export DL_URL='<download URL from the transfer>'")
        print("  seq %d | xargs -P %d -I{} /usr/bin/time -f '%%e s' sh -c \\" % (p, p))
        print("      'curl -sS -o /dev/null -w \"%%{size_download} bytes %%{speed_download} B/s\\\\n\" \"$DL_URL\"'")
    print("")
    print("Server RSS: run the upload/download while sampling the FileSender PHP-FPM")
    print("or web server process, e.g.:")
    print("  PID=$(pgrep -f 'php-fpm' | head -1); grep -E 'VmRSS|VmHWM' /proc/$PID/status")
    print("  # or pass --metrics-cmd / --rss-url to this harness on the Sendwerk side.")
    print("")
    print("Honest limitations of the comparison:")
    print("  - TeraReceiver (parallel browser download) needs FileSender 3.11+ with")
    print("    terareceiver_enabled/terareceiver_allowed; it is a browser web-worker")
    print("    feature, so there is no official CLI invocation for it. Measuring it")
    print("    requires the browser UI and its own timing, not these curl commands.")
    print("  - TeraSender (parallel browser upload) is also a browser module; the")
    print("    official filesender.py client uses --threads only when the server")
    print("    reports terasender_enabled=true. It is not a TeraSender browser run.")
    print("  - FileSender's chunk size comes from its server info (upload_chunk_size);")
    print("    verify it matches %d bytes before comparing throughput." % (5 * MIB))
    print("  - These commands measure a PHP/FileSender deployment, not Sendwerk;")
    print("    record host, storage, database and network, and do not mix numbers.")


def build_parser():
    parser = argparse.ArgumentParser(
        description="Benchmark Sendwerk upload/download with parallel workers (stdlib only).",
        epilog="Example: python3 scripts/benchmark.py --base https://files.sendwerk.eu "
               "--api-key CODE --size-mb 100 --parallel 1,3,8 --out result.json",
    )
    parser.add_argument("--base", help="Sendwerk base URL, e.g. https://files.sendwerk.eu")
    auth = parser.add_mutually_exclusive_group()
    auth.add_argument("--api-key", help="Sendwerk API key, sent as Authorization: Bearer")
    auth.add_argument("--access-code",
                      help="access code sent via POST /access form code=... to obtain a session cookie")
    parser.add_argument("--size-mb", type=float, default=100.0,
                        help="file size in MiB (default: 100)")
    parser.add_argument("--parallel", type=parse_parallel, default=[1, 3, 8],
                        help="comma separated worker counts (default: 1,3,8)")
    parser.add_argument("--out", default="result.json",
                        help="JSON report path (default: result.json)")
    parser.add_argument("--chunk-size-bytes", type=int, default=None,
                        help="override chunk size; default uses the server-reported value")
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED,
                        help="deterministic payload seed (default: %d)" % DEFAULT_SEED)
    parser.add_argument("--attempts", type=int, default=3,
                        help="PUT attempts per chunk before failing (default: 3)")
    parser.add_argument("--timeout", type=float, default=120.0,
                        help="per-request timeout in seconds (default: 120)")
    parser.add_argument("--insecure", action="store_true",
                        help="do not verify TLS certificates")
    parser.add_argument("--pid", type=int, default=None,
                        help="local sendwerk server PID for /proc/<pid>/status VmHWM/VmRSS")
    parser.add_argument("--metrics-cmd", default=None,
                        help="shell command printing VmHWM/VmRSS or an RSS value in KiB")
    parser.add_argument("--rss-url", default=None,
                        help="URL returning JSON with rss_kib/rss_mb/rss_bytes if exposed")
    parser.add_argument("--url-to-compare", default=None,
                        help="FileSender instance URL: print comparison commands only, run nothing")
    parser.add_argument("--test-file-path", default="/tmp/sendwerk-bench-test.bin",
                        help="test file path shown in --url-to-compare commands")
    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.size_mb <= 0:
        parser.error("--size-mb must be > 0")
    if args.attempts < 1:
        parser.error("--attempts must be >= 1")
    size_bytes = int(round(args.size_mb * MIB))
    if size_bytes < 1:
        parser.error("--size-mb is too small")

    if args.url_to_compare:
        print_comparison(
            args.url_to_compare,
            args.parallel,
            args.size_mb,
            size_bytes,
            args.test_file_path,
        )
        return 0

    if not args.base:
        parser.error("--base is required unless --url-to-compare is given")
    if not args.api_key and not args.access_code:
        parser.error("one of --api-key or --access-code is required")

    client = SendwerkClient(
        args.base,
        api_key=args.api_key,
        access_code=args.access_code,
        insecure=args.insecure,
        timeout=args.timeout,
    )
    metrics = MetricsCollector(
        pid=args.pid, metrics_cmd=args.metrics_cmd, rss_url=args.rss_url, timeout=10
    )

    date_vienna, date_utc, tz_label = now_vienna()
    report = {
        "schema": SCHEMA_VERSION,
        "tool": "sendwerk-benchmark",
        "generated_at": date_vienna,
        "generated_at_utc": date_utc,
        "timezone": tz_label,
        "host": {
            "platform": platform.platform(),
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "python_implementation": platform.python_implementation(),
            "cpu_count": os.cpu_count(),
            "hostname": platform.node(),
        },
        "base": args.base,
        "config": {
            "size_mb": args.size_mb,
            "size_bytes": size_bytes,
            "parallel": args.parallel,
            "chunk_size_bytes_requested": args.chunk_size_bytes,
            "seed": args.seed,
            "attempts": args.attempts,
            "timeout_s": args.timeout,
            "auth": "api-key-header" if args.api_key else "access-code-session",
            "download_concurrency": "equal to upload parallel value per run",
        },
        "throughput_unit": "MiB/s (1 MiB = 1048576 bytes)",
        "results": [],
        "notes": [
            "Download phase issues `parallel` concurrent full-file GETs and reports "
            "aggregate MiB/s; mb_per_s_per_client is the same wall time for one file.",
            "Server peak RSS is recorded only when --pid, --metrics-cmd or --rss-url "
            "is supplied (or shows the client's own peak RSS from getrusage).",
        ],
    }

    exit_code = 0
    try:
        for index, parallel in enumerate(args.parallel, start=1):
            result = run_one(
                client, size_bytes, parallel, args.chunk_size_bytes, args.seed,
                args.attempts, args.timeout, metrics, index,
            )
            report["results"].append(result)
    except Exception as error:
        exit_code = 1
        report["error"] = str(error)
        log("ERROR: %s" % error)
    finally:
        report["notes"].extend(metrics.notes)
        report["finished_at"] = now_vienna()[0]
        out_dir = os.path.dirname(os.path.abspath(args.out))
        if out_dir and not os.path.isdir(out_dir):
            os.makedirs(out_dir, exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as handle:
            json.dump(report, handle, indent=2, sort_keys=False)
            handle.write("\n")
        log("wrote %s" % args.out)

    if exit_code == 0 and report["results"]:
        print("%-8s %12s %12s %12s %12s" % ("parallel", "up MiB/s", "up s", "down MiB/s", "down s"))
        for item in report["results"]:
            print("%-8d %12s %12.3f %12s %12.3f" % (
                item["parallel"],
                item["upload"]["mb_per_s"],
                item["upload"]["wall_s"],
                item["download"]["mb_per_s"],
                item["download"]["wall_s"],
            ))
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
