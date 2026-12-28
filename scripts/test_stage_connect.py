import hashlib
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from stage_connect import DESTINATION, stage


class ConnectReleaseTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.source = Path(temporary.name)
        self.target = self.source / "bundle"
        self.version, self.pin = (DESTINATION / "pin").read_text().split()
        self.sums = (DESTINATION / "SHA256SUMS").read_bytes()
        (self.source / "SHA256SUMS").write_bytes(self.sums)
        for tag in ("chromium", "firefox"):
            path = self.source / f"kaponir-connect-{tag}-{self.version}.zip"
            path.write_bytes((DESTINATION / f"{tag}.zip").read_bytes())
        self.cli = self.source / f"kaponir-connect-{self.version}.tgz"
        self.cli.write_bytes((DESTINATION / "cli.tgz").read_bytes())

    def test_roundtrip_official_filenames_and_versions(self):
        stage(self.source, self.version, self.pin, self.target)
        for path in self.target.iterdir():
            self.assertEqual(path.read_bytes(), (DESTINATION / path.name).read_bytes())
        for browser in ("chromium", "firefox"):
            with ZipFile(self.target / f"{browser}.zip") as archive:
                self.assertIsNone(archive.testzip())
                self.assertEqual(json.loads(archive.read("manifest.json"))["version"], self.version)
        with tarfile.open(self.target / "cli.tgz", "r:gz") as archive:
            pkg = json.load(archive.extractfile("package/package.json"))
            self.assertEqual(pkg["name"], "@kaponir/connect")
            self.assertEqual(pkg["version"], self.version)

    def test_reject_modified_archives_or_checksum_list_before_staging(self):
        self.cli.write_bytes(b"modified")
        with self.assertRaises(ValueError):
            stage(self.source, self.version, self.pin, self.target)
        self.cli.write_bytes((DESTINATION / "cli.tgz").read_bytes())
        sums = self.sums + b"extra entry\n"
        (self.source / "SHA256SUMS").write_bytes(sums)
        with self.assertRaises(ValueError):
            stage(self.source, self.version, self.pin, self.target)
        with self.assertRaises(ValueError):
            stage(self.source, self.version, hashlib.sha256(sums).hexdigest(), self.target)
        with self.assertRaises(ValueError):
            stage(self.source, "../0.5.0", self.pin, self.target)
        self.assertFalse(self.target.exists())


if __name__ == "__main__":
    unittest.main()
