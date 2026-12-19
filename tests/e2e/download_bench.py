"""Linux loopback benchmark. Verify every byte, report timings without flaky thresholds."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request

base = "http://127.0.0.1:8973"
mib = 1024 * 1024


def call(path, body, method="POST"):
    kind = "application/octet-stream"
    if isinstance(body, dict):
        kind = "application/json"
        body = json.dumps(body).encode()
    req = urllib.request.Request(base + path, body, {"Content-Type": kind}, method=method)
    with urllib.request.urlopen(req, timeout=30) as reply:
        return json.loads(reply.read() or b"{}")


def benchmark(server):
    for _ in range(100):
        if server.poll() is not None:
            raise RuntimeError("server exited")
        try:
            with urllib.request.urlopen(base + "/status", timeout=1):
                break
        except OSError:
            time.sleep(0.1)
    else:
        raise RuntimeError("server not ready")

    tid = call("/rest/transfer", {})["id"]
    root = "/rest/transfer/" + tid
    item = call(root + "/file", {"name": "bench.bin", "size": 24*mib, "chunk_size": 2*mib})
    fid = item["file_id"]
    digest = hashlib.sha256()
    for i in range(12):
        data = bytes([i]) * (2*mib)
        digest.update(data)
        call(f"{root}/file/{fid}/chunk/{i}", data, "PUT")
    call(root + "/complete", {})

    def download(_):
        actual = hashlib.sha256()
        with urllib.request.urlopen(f"{base}/download/{tid}/{fid}", timeout=60) as reply:
            while block := reply.read(128 * 1024):
                actual.update(block)
        if actual.digest() != digest.digest():
            raise ValueError("download mismatch")

    for clients in (1, 8):
        rates = []
        for _ in range(3):
            start = time.perf_counter()
            with concurrent.futures.ThreadPoolExecutor(clients) as pool:
                list(pool.map(download, range(clients)))
            elapsed = time.perf_counter() - start
            rates.append(round(24 * clients / elapsed, 1))
        status = Path(f"/proc/{server.pid}/status").read_text().splitlines()
        peak = next(line for line in status if line.startswith("VmHWM:"))
        print(f"download-bench clients={clients} {statistics.median(rates)} MiB/s "
              f"{peak} samples={rates}")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        env = dict(os.environ, SENDWERK_ADDR=base[7:], SENDWERK_STORAGE=work+"/chunks",
                   SENDWERK_DB=work+"/db.redb", SENDWERK_AUTH_REQUIRED="0",
                   SENDWERK_BASE_URL=base, SENDWERK_READ_SLOTS="4")
        with subprocess.Popen([sys.argv[1]], env=env, stdout=subprocess.DEVNULL) as proc:
            try:
                benchmark(proc)
            finally:
                proc.terminate()
                try:
                    proc.wait(10)
                except subprocess.TimeoutExpired:
                    proc.kill()
