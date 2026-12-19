import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest

from scripts import release_sync as sync


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        for path in ["docs", "deploy"]:
            shutil.copytree(path, Path(tmp.name) / path)
        for path in ["README.md", "DEPLOY.md", "Cargo.toml", "Cargo.lock", "CHANGELOG.md",
                     "crates/sendwerk-api/openapi.json", "docker-compose.yml",
                     "install.sh"]:
            target = Path(tmp.name) / path
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(path, target)
        os.chdir(tmp.name)
        self.version = f"{sync.number(sync.validate())[0] + 1}.2.3"
        log = Path("CHANGELOG.md")
        log.write_text(f"## {self.version} (2031-02-20)\n\nSend <a> & verify.\n\n" + log.read_text())
        sync.prepare(self.version)
        self.assertEqual(sync.validate(), self.version)
        self.digest = "sha256:" + "a" * 64

    def snapshot(self):
        return {p: p.read_bytes() for p in Path(".").rglob("*") if p.is_file()}

    def test_release(self):
        config = Path(sync.STORE + "config.json")
        old = json.loads(config.read_text())["tipi_version"]
        sync.render(self.version, 5242880, self.digest)
        self.assertEqual(json.loads(config.read_text())["tipi_version"], old + 1)
        self.assertIn("Send &lt;a&gt; &amp; verify.", Path("docs/index.html").read_text())
        self.assertIn("5.00 MiB", Path("docs/banner.svg").read_text())
        self.assertIn(self.digest, Path(sync.UMBREL + "docker-compose.yml").read_text())
        before = self.snapshot()
        sync.render(self.version, 5242880, self.digest)
        self.assertEqual(before, self.snapshot())

    def test_bad_input(self):
        for version in ["v2.0.0", "1.0.0-rc.1", "01.3.2", "1.2.3/other"]:
            with self.assertRaises(ValueError):
                sync.number(version)
        with self.assertRaises(ValueError):
            sync.render(self.version, 1, "sha256:123")
        Path("deploy/forgotten.yaml").write_text(sync.IMAGE + "v0.1.0")
        with self.assertRaisesRegex(ValueError, "forgotten"):
            sync.render(self.version, 1, self.digest)

    def test_store(self):
        base = Path("store/apps/sendwerk")
        base.mkdir(parents=True)
        config = base / "config.json"
        config.write_text('{"version":"v0.6.0","tipi_version":1,"updated_at":1}')
        compose = base / "docker-compose.json"
        compose.write_text('{"services":[{"name":"sendwerk","isMain":true,"image":"old","environment":["keep"]}]}')
        Path("store/README.md").write_text("- Image old\n## Updating the app\n\nManual.\n\n## Checks")
        for _ in range(2):
            sync.store("v" + self.version, "store")
        self.assertEqual(json.loads(config.read_text())["tipi_version"], 2)
        service = json.loads(compose.read_text())["services"][0]
        self.assertEqual(service["environment"], ["keep"])
        self.assertEqual(service["image"], sync.IMAGE + "v" + self.version)
