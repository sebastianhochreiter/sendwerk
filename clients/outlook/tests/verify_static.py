#!/usr/bin/env python3
"""Static checks for the Sendwerk Outlook add-in (stdlib only).

  * manifest.xml is well-formed and uses the expected namespaces/requirements
  * every local URL in the manifest points at a file in this folder
  * every element id used by taskpane.js exists in taskpane.html
  * the PNG icons have the sizes the manifest asks for
"""
from __future__ import annotations

import pathlib
import re
import struct
import sys
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parent.parent
NS = {
    "a": "http://schemas.microsoft.com/office/appforoffice/1.1",
    "xsi": "http://www.w3.org/2001/XMLSchema-instance",
    "bt": "http://schemas.microsoft.com/office/officeappbasictypes/1.0",
    "vo": "http://schemas.microsoft.com/office/mailappversionoverrides",
}
EXPECTED_ICONS = {16, 32, 64, 80}


def main() -> int:
    problems: list[str] = []

    tree = ET.parse(ROOT / "manifest.xml")
    manifest = tree.getroot()
    print("manifest.xml: well-formed XML")
    print("  OfficeApp Id:", manifest.findtext("a:Id", namespaces=NS))
    print("  xsi:type:", manifest.get("{http://www.w3.org/2001/XMLSchema-instance}type"))
    print("  Permissions:", manifest.findtext("a:Permissions", namespaces=NS))
    req = manifest.find("a:Requirements/a:Sets/a:Set", NS)
    if req is None:
        problems.append("manifest has no Mailbox requirement set")
    else:
        print("  Requirements: Set", req.get("Name"), "MinVersion", req.get("MinVersion"))
        if req.get("Name") != "Mailbox" or float(req.get("MinVersion", "0")) < 1.8:
            problems.append("manifest must require Mailbox 1.8 or newer")
    hosts = [h.get("Name") for h in manifest.findall("a:Hosts/a:Host", NS)]
    print("  Hosts:", hosts)
    if "Mailbox" not in hosts:
        problems.append("manifest has no Mailbox host")
    vo = manifest.find("vo:VersionOverrides", NS)
    if vo is None:
        problems.append("manifest has no VersionOverrides")
    else:
        ext = vo.findall(".//vo:ExtensionPoint", NS)
        print("  VersionOverrides ExtensionPoints:", [e.get("{http://www.w3.org/2001/XMLSchema-instance}type") for e in ext])
        if not ext:
            problems.append("VersionOverrides has no ExtensionPoint")

    text = (ROOT / "manifest.xml").read_text(encoding="utf-8")
    local_urls = sorted(set(re.findall(r"https://localhost:3000/([A-Za-z0-9_./-]+)", text)))
    missing = [u for u in local_urls if not (ROOT / u).is_file()]
    print("  local files referenced:", ", ".join(local_urls))
    if missing:
        problems.append(f"manifest references missing files: {missing}")

    js = (ROOT / "taskpane.js").read_text(encoding="utf-8")
    html = (ROOT / "taskpane.html").read_text(encoding="utf-8")
    js_ids = set(re.findall(r'\$\("([A-Za-z0-9_]+)"\)', js))
    html_ids = set(re.findall(r'id="([A-Za-z0-9_]+)"', html))
    absent = sorted(js_ids - html_ids)
    print(f"  taskpane.js ids: {len(js_ids)} used, {len(absent)} missing in taskpane.html")
    if absent:
        problems.append(f"JS references ids not in HTML: {absent}")
    unused = sorted(html_ids - js_ids)
    if unused:
        print("  HTML ids not referenced by JS (informational):", ", ".join(unused))

    for size in sorted(EXPECTED_ICONS):
        path = ROOT / "assets" / f"icon-{size}.png"
        if not path.is_file():
            problems.append(f"missing asset {path.name}")
            continue
        data = path.read_bytes()
        if data[:8] != b"\x89PNG\r\n\x1a\n":
            problems.append(f"{path.name} is not a PNG")
            continue
        w, h, depth, ctype = struct.unpack(">IIBB", data[16:26])
        print(f"  asset {path.name}: {w}x{h}, {depth}-bit, colour type {ctype}, {len(data)} bytes")
        if (w, h) != (size, size):
            problems.append(f"{path.name} is {w}x{h}, expected {size}x{size}")

    if problems:
        print("\nPROBLEMS:")
        for p in problems:
            print("  -", p)
        return 1
    print("\nstatic checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
