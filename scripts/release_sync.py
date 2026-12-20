"""Generate Sendwerk release references without rewriting historical notes."""
import datetime as dt
import html
import json
from pathlib import Path
import re
import sys
import tomllib

VERSION = r"(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*)){2}"
IMAGE = "ghcr.io/sebastianhochreiter/sendwerk:"
STORE = "deploy/runtipi/apps/sendwerk/"
UMBREL = "deploy/umbrel/sendwerk/"
EASY = "deploy/easypanel/meta.yaml"
CASA = "deploy/casaos/Apps/Sendwerk/docker-compose.yml"
PINS = ["docker-compose.yml", "DEPLOY.md", "deploy/APPSTORES.md", EASY,
        STORE + "docker-compose.yml", CASA, "docs/llms.txt"]
BLOCK = r"(?s)(?<=<!-- release:start -->\n).*?(?=\n<!-- release:end -->)"


def number(version):
    if not re.fullmatch(VERSION, version):
        raise ValueError(f"expected stable X.Y.Z, got {version!r}")
    return tuple(map(int, version.split(".")))


def notes(version):
    number(version)
    match = re.search(r"^## " + re.escape(version) + r" \(([-0-9]+)\)\n\n([^\n]+)",
                      Path("CHANGELOG.md").read_text(), re.M)
    if not match or match[2].startswith("#") or len(match[2]) > 220:
        raise ValueError("add a short plain-text summary below the dated changelog heading")
    return dt.date.fromisoformat(match[1]), match[2]


def source():
    version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    notes(version)
    return version


def replace(path, pattern, value, count=1):
    p = Path(path)
    before = p.read_text()
    after, n = re.subn(pattern, lambda _: value, before, flags=re.M)
    if n != count:
        raise ValueError(f"{path}: expected {count} matches for {pattern}, found {n}")
    if before != after:
        p.write_text(after)


def prepare(version):
    notes(version)
    if number(version) < number(source()):
        raise ValueError("refusing source downgrade")
    replace("Cargo.toml", r'(?<=^version = ")' + VERSION + '"$', version + '"')
    for crate in ["api", "storage", "db", "core", "cli"]:
        replace("Cargo.lock", rf'(?<=name = "sendwerk-{crate}"\nversion = ")' + VERSION, version)
    replace("crates/sendwerk-api/openapi.json", r'(?<=    "version": ")' + VERSION, version)


def validate():
    version = source()
    packages = tomllib.loads(Path("Cargo.lock").read_text())["package"]
    versions = [p["version"] for p in packages if p["name"].startswith("sendwerk-")]
    spec = json.loads(Path("crates/sendwerk-api/openapi.json").read_text())
    if not versions or any(v != version for v in versions) or spec["info"]["version"] != version:
        raise ValueError("Cargo.lock or OpenAPI version differs from Cargo.toml")
    for path in ["install.sh", "deploy/sendwerk-update.sh"]:
        script = Path(path).read_text()
        for token in ["releases/latest", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]:
            if token not in script:
                raise ValueError(f"{path} missing {token}")
    return version


def render(version, size, digest):
    date, summary = notes(version)
    if not re.fullmatch("sha256:[0-9a-f]{64}", digest) or size <= 0:
        raise ValueError("invalid digest or binary size")
    config = Path(STORE + "config.json")
    data = json.loads(config.read_text())
    if number(version) < number(data["version"]) or number(version) > number(source()):
        raise ValueError("release outside supported range")
    tag = "v" + version
    for path in PINS:
        replace(path, re.escape(IMAGE) + "v" + VERSION, IMAGE + tag)
    replace(UMBREL + "docker-compose.yml", re.escape(IMAGE) + "v" + VERSION + "@sha256:[a-f0-9]{64}",
            IMAGE + tag + "@" + digest)
    replace(UMBREL + "umbrel-app.yml", "^version: v" + VERSION + "$", "version: " + tag)
    replace(UMBREL + "umbrel-app.yml", "^releaseNotes: .*", "releaseNotes: " + json.dumps(summary))
    replace(CASA, r"^  - amd64(?:\n  - arm64)?$", "  - amd64\n  - arm64")
    if data["version"] != version or data["supported_architectures"] != ["amd64", "arm64"]:
        data["tipi_version"] += 1
        data["updated_at"] = max(data["updated_at"] + 1, (date - dt.date(1970, 1, 1)).days * 86400000)
        data["version"] = version
        data["supported_architectures"] = ["amd64", "arm64"]
        config.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")
    entry = f"  - date: {date}\n    description: Sendwerk {tag}\n"
    if entry not in Path(EASY).read_text():
        replace(EASY, "^changeLog:\n", "changeLog:\n" + entry)
    mib = f"{size / 1048576:.2f}"
    anchor = version.replace(".", "") + "-" + str(date)
    replace("README.md", BLOCK, f"[Sendwerk {version}](CHANGELOG.md#{anchor}) — {html.escape(summary)}")
    replace("README.md", r"(?<=badge/binary-)[\d.]+(?=%20MiB)", mib)
    replace("DEPLOY.md", r"(?<=# about )[\d.]+(?= MiB)", mib)
    replace("docs/banner.svg", r"[\d.]+(?= MiB binary)", mib)
    replace("docs/llms.txt", r"[\d.]+(?= MiB on x86_64)", mib)
    lead = f"Sendwerk {version} — {summary} Linux binaries and containers for amd64 and arm64."
    for path in ["docs/llms.txt", "docs/llms-full.txt"]:
        replace(path, "^Release: .*", "Release: " + lead)
    replace("docs/index.html", BLOCK, '<p class="lead">' + html.escape(lead) + '</p>')
    replace("docs/index.html", r'(?<="softwareVersion":")' + VERSION, version)
    replace("docs/security.html", r'(?<=releases/latest">Sendwerk )' + VERSION, version)
    for path in Path("docs").rglob("*.html"):
        for v in re.findall(r'"softwareVersion"\s*:\s*"([^"]+)"', path.read_text()):
            if v != version:
                raise ValueError(f"unmanaged softwareVersion in {path}")
    for path in Path("deploy").rglob("*"):
        if path.suffix in {".yml", ".yaml", ".json", ".ts", ".md", ".sh"}:
            for pin in re.findall(re.escape(IMAGE) + r"([\w.-]+)", path.read_text()):
                if pin != tag:
                    raise ValueError(f"stale image in {path}: {pin}")


def store(tag, root):
    version = tag.removeprefix("v")
    date, _ = notes(version)
    base = Path(root) / "apps/sendwerk"
    config = base / "config.json"
    compose = base / "docker-compose.json"
    data = json.loads(config.read_text())
    services = json.loads(compose.read_text())
    app, = [s for s in services["services"] if s.get("isMain")]
    if app["name"] != "sendwerk" or number(data["version"].removeprefix("v")) > number(version):
        raise ValueError("unexpected store service or downgrade")
    if data["version"] != tag or app["image"] != IMAGE + tag or data["supported_architectures"] != ["amd64", "arm64"]:
        data["tipi_version"] += 1
        data["updated_at"] = max(data["updated_at"] + 1, (date - dt.date(1970, 1, 1)).days * 86400000)
        data.update(version=tag, supported_architectures=["amd64", "arm64"], website="https://sendwerk.eu/")
        app["image"] = IMAGE + tag
        for path, obj in [(config, data), (compose, services)]:
            path.write_text(json.dumps(obj, indent=2, ensure_ascii=False) + "\n")
    replace(Path(root) / "README.md", "^-[ ]Image .*", f"- Image `{IMAGE}{tag}`, amd64 and arm64")
    replace(Path(root) / "README.md", "(?s)(?<=## Updating the app\n\n).*?(?=\n\n## Checks)",
            "Sendwerk opens and merges a tested update PR after verifying each stable release.")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["store", tag, root] if tag.startswith("v"):
            store(tag, root)
        case ["prepare", version]:
            prepare(version)
            validate()
        case ["check"]:
            validate()
        case ["tag", tag]:
            if tag != "v" + validate():
                sys.exit("tag does not match Cargo.toml")
        case ["render", tag, size, digest] if tag.startswith("v"):
            render(tag[1:], int(size), digest)
        case _:
            sys.exit("expected check | prepare X.Y.Z | tag vX.Y.Z | render vX.Y.Z BYTES DIGEST")
