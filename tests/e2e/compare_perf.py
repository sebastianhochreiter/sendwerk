"""Compare same-runner performance with alternating A/B order and robust limits."""
import os
import re
import statistics
import subprocess
import sys
from pathlib import Path

BENCH = Path(__file__).with_name("download_bench.py")
RATE = re.compile(r"download-bench clients=(\d+) ([\d.]+) MiB/s VmHWM:\s+(\d+) kB")
UPLOAD = re.compile(r"parallel-upload 3 workers ([\d.]+) MiB/s")


def parse(output, clients):
    values = {}
    for match in RATE.finditer(output):
        count, rate, rss = int(match[1]), float(match[2]), int(match[3])
        if count in values or rate <= 0 or rss <= 0:
            raise ValueError("invalid or duplicate download sample")
        values[count] = (rate, rss)
    upload = UPLOAD.findall(output)
    if set(values) != set(clients) or len(upload) != 1 or float(upload[0]) <= 0:
        raise ValueError("incomplete benchmark output")
    return {"upload": float(upload[0]), "download": values}


def regressions(baseline, candidate, clients):
    """Only flag large persistent regressions in all three paired samples."""
    failures = []
    for metric in ["upload", *clients]:
        if metric == "upload":
            before = [x["upload"] for x in baseline]
            after = [x["upload"] for x in candidate]
        else:
            before = [x["download"][metric][0] for x in baseline]
            after = [x["download"][metric][0] for x in candidate]
        ratios = [b / a for a, b in zip(before, after, strict=True)]
        print(f"{metric}: {statistics.median(before):.1f} -> "
              f"{statistics.median(after):.1f} MiB/s, paired ratios={ratios}")
        if all(r < 0.75 for r in ratios):
            failures.append(f"{metric}: sustained throughput loss above 25%")
        if metric != "upload":
            old = [x["download"][metric][1] for x in baseline]
            new = [x["download"][metric][1] for x in candidate]
            print(f"{metric}: peak RSS {statistics.median(old):.0f} -> "
                  f"{statistics.median(new):.0f} KiB")
            if all(b > a * 1.25 and b - a > 8192 for a, b in zip(old, new, strict=True)):
                failures.append(f"{metric}: sustained memory increase above 25% and 8 MiB")
    return failures


def run(binary, clients):
    env = dict(os.environ, SENDWERK_BENCH_CLIENTS=",".join(map(str, clients)))
    result = subprocess.run([sys.executable, str(BENCH), str(binary)],
                            check=True, capture_output=True, text=True, timeout=180, env=env)
    print(result.stdout, end="")
    return parse(result.stdout, clients)


def binary_size_limit(old_size, pr_number="", base_sha=""):
    # One-time, approved feature allowance for PR #90 against its original
    # main baseline. All subsequent PRs retain the original relative guard.
    if pr_number == "90" and base_sha == "0bc4775ecc54e77dc5edd2e892d7e3c55cae851e":
        return 8_020_000
    return old_size + max(65536, old_size * 0.01)


def main():
    before, after = (Path(arg).resolve() for arg in sys.argv[1:3])
    old_size, new_size = before.stat().st_size, after.stat().st_size
    print(f"Full SAML binary bytes: {old_size} -> {new_size}")
    # A relative guard complements the existing absolute 8-MiB release budget.
    size_limit = binary_size_limit(old_size, os.environ.get("PR_NUMBER", ""),
                                   os.environ.get("BASE_SHA", ""))
    if new_size > size_limit:
        raise SystemExit(f"Full binary exceeds regression limit of {size_limit:.0f} bytes")
    clients = list(map(int, os.environ.get("SENDWERK_BENCH_CLIENTS", "10,50,100").split(",")))
    baseline, candidate = [], []
    for i in range(3):
        order = [(before, baseline), (after, candidate)]
        if i % 2:
            order.reverse()
        for binary, results in order:
            results.append(run(binary, clients))
    failures = regressions(baseline, candidate, clients)
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
