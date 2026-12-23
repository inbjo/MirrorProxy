"""Offline checks for per-target Nightly publication."""
from contextlib import chdir
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
scripts = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("nightly", scripts / "publish-nightly.py")
nightly = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nightly)


class NightlyTests(unittest.TestCase):
    def setUp(self):
        self.assets = {}
        self.sha = "a" * 40
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        Path("scripts").symlink_to(scripts)
        self.enterContext(patch.dict(os.environ, GITHUB_SHA=self.sha, GITHUB_REPOSITORY="owner/repo"))
        self.enterContext(patch.object(nightly, "gh", self.github))

    def github(self, *args):
        if args[0] == "api":
            if args[1].endswith("/git/ref/heads/main"):
                return self.sha
            if args[1].endswith("/git/matching-refs/tags/nightly"):
                return '[{"ref":"refs/tags/nightly"}]'
            if args[1:3] == ("-X", "PATCH"):
                self.assertTrue(args[3].endswith("/git/refs/tags/nightly"))
                return ""
            if args[1] == "--paginate":
                return "123"
            if args[1].endswith("/releases/tags/nightly"):
                return json.dumps({"assets": list(self.assets.values())})
        if args[:4] == ("release", "upload", "nightly", "--clobber"):
            for item in args[4:]:
                path, _, label = item.partition("#")
                file = Path(path)
                if file.name == "SHA256SUMS":
                    self.sums = file.read_text()
                self.assets[file.name] = dict(name=file.name, state="uploaded", label=label,
                                              digest="sha256:" + nightly.sha256(file))
            return ""
        if args[:3] == ("release", "edit", "nightly"):
            self.body = Path(args[-1]).read_text()
            return ""
        self.fail(args)

    def publish(self, names, content=b"package"):
        if isinstance(names, str):
            names = [names]
        root = Path("release-artifacts")
        root.mkdir(exist_ok=True)
        for path in root.iterdir():
            path.unlink()
        for name in names:
            (root / name).write_bytes(content)
            (root / (name + ".sha256")).write_text(f"{hashlib.sha256(content).hexdigest()}  {name}\n")
        with patch.dict(os.environ, EXPECTED_ARCHIVE=",".join(names)):
            nightly.main()

    def test_independent_targets_retry_and_commit_change(self):
        client = "mirrorproxy-client-x86_64-pc-windows-msvc.zip"
        server = "mirrorproxy-server-x86_64-unknown-linux-musl.tar.gz"
        mac_x64 = "mirrorproxy-client-x86_64-apple-darwin.tar.gz"
        mac_arm64 = "mirrorproxy-client-aarch64-apple-darwin.tar.gz"
        self.publish([mac_x64, mac_arm64])
        self.sha = os.environ["GITHUB_SHA"] = "b" * 40
        self.publish(server)
        self.assertIn(server, self.body)
        self.assertNotIn(mac_arm64, self.body)
        self.publish(client)
        self.publish(client, b"retry")
        self.assertEqual(len(self.sums.splitlines()), 2)
        self.assertIn(hashlib.sha256(b"retry").hexdigest(), self.sums)
        self.assertIn(server, self.sums)
        self.assertIn(client, self.body)
        self.assertNotIn(mac_arm64, self.sums)
        self.publish([mac_x64, mac_arm64])
        self.assertEqual(len(self.sums.splitlines()), 4)
        self.assertIn(mac_x64, self.body)
        self.assertIn(mac_arm64, self.body)

    def test_rejects_corruption_missing_expected_and_superseded_commits(self):
        name = "mirrorproxy-server-aarch64-pc-windows-msvc.zip"
        self.sha = "c" * 40
        self.publish(name)
        self.assertFalse(self.assets)
        self.sha = os.environ["GITHUB_SHA"]
        self.publish(name)
        self.assets[name]["digest"] = "sha256:" + "0" * 64
        self.assertEqual(nightly.current_packages(self.assets.values(), self.sha), {})
        with self.assertRaises(ValueError):
            nightly.artifacts(
                Path("release-artifacts"),
                f"{name},mirrorproxy-client-aarch64-apple-darwin.tar.gz",
            )
        (Path("release-artifacts") / name).write_bytes(b"corrupt")
        with self.assertRaises(ValueError):
            nightly.artifacts(Path("release-artifacts"), name)


if __name__ == "__main__":
    unittest.main()
