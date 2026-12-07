import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
TRUST = ROOT / "deploy/community-trust"
spec = importlib.util.spec_from_file_location(
    "community_installer", ROOT / "install.py"
)
install = importlib.util.module_from_spec(spec)
spec.loader.exec_module(install)


class CommunityInstaller(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)

    def archive(self, target):
        (target / install.MANIFEST).write_bytes((TRUST / "v1.0.4.json").read_bytes())
        (target / (install.MANIFEST + ".sig")).write_bytes(
            (TRUST / "v1.0.4.sig").read_bytes()
        )

    def test_embedded_key_and_signature_from_public_release(self):
        self.assertEqual(
            install.PUBLIC_KEY, (TRUST / "community-ed25519.hex").read_text().strip()
        )
        self.archive(self.work)
        self.assertEqual(
            install.verify_manifest(self.work, "1.0.4")["version"], "1.0.4"
        )
        with self.assertRaisesRegex(ValueError, "identity"):
            install.verify_manifest(self.work, "1.0.6")
        file = self.work / install.MANIFEST
        file.write_bytes(file.read_bytes() + b"\n")
        with self.assertRaisesRegex(ValueError, "signature"):
            install.verify_manifest(self.work)

    def test_future_release_requires_actions_bundle_even_with_valid_historical_signature(
        self,
    ):
        self.archive(self.work)
        path = self.work / install.MANIFEST
        value = json.loads(path.read_bytes())
        value["version"] = "1.0.5"
        path.write_text(json.dumps(value))
        with (
            patch.object(install, "verify_legacy") as legacy,
            self.assertRaisesRegex(ValueError, "signature"),
        ):
            install.verify_manifest(self.work, "1.0.5")
        legacy.assert_not_called()

    def test_modified_verifier_archive_never_executes(self):
        (self.work / install.VERIFIER_ARCHIVE).write_bytes(b"invalid archive")
        with (
            patch.object(install.subprocess, "run") as run,
            self.assertRaisesRegex(ValueError, "archive"),
        ):
            install.verify_with_github_cli(self.work, "1.0.5", "a" * 40)
        run.assert_not_called()

    @patch.object(install.platform, "machine", return_value="aarch64")
    def test_binary_digest_and_origin_checked_before_execution(self, machine):
        self.archive(self.work)
        doc = install.verify_manifest(self.work)
        asset = install.binary_asset(doc)
        self.assertEqual(asset["arch"], "arm64")
        with (
            patch.object(install, "fetch", return_value=(asset["size"], "b" * 64)),
            patch.object(subprocess, "check_output") as execute,
        ):
            with self.assertRaisesRegex(ValueError, "match the signed release"):
                install.download_cli(doc, self.work)
            execute.assert_not_called()
        asset["url"] = "https://example.org/kaponir"
        with patch.object(install, "fetch") as fetch:
            with self.assertRaisesRegex(ValueError, "signed Linux binary"):
                install.download_cli(doc, self.work)
            fetch.assert_not_called()

    def test_latest_uses_the_public_stable_tag_for_this_repository(self):
        base = f"https://github.com/{install.REPO}/releases"
        with patch.object(install.urllib.request, "urlopen") as fetch:
            response = fetch.return_value.__enter__.return_value
            response.geturl.return_value = base + "/tag/v1.0.5"
            self.assertEqual(install.latest(), "1.0.5")
            request = fetch.call_args.args[0]
            self.assertEqual(
                (request.method, request.full_url), ("HEAD", base + "/latest")
            )
            for url in (
                base + "/drafts/123",
                base + "/tag/v1.0.6-rc.1",
                base + "/tag/v1.0.5?other",
                base + "/tag/v1.0/../../x",
                "https://github.com/another/repository/releases/tag/v1.0.5",
                "http://github.com/miqonee/Kaponir/releases/tag/v1.0.5",
            ):
                with (
                    self.subTest(url=url),
                    self.assertRaisesRegex(ValueError, "stable"),
                ):
                    response.geturl.return_value = url
                    install.latest()

    def test_source_project_uses_separate_clean_install(self):
        f = self.work / "compose.yaml"
        line = "    image: ghcr.io/miqonee/kaponir-proxy@sha256:" + "a" * 64 + "\n"
        f.write_text("services:\n  kaponir:\n" + line)
        self.assertEqual(install.existing_project(self.work), f)
        f.write_text(f.read_text() + "    build: .\n")
        self.assertIsNone(install.existing_project(self.work))
        f.write_text("services:\n  kaponir:\n    image: example.local/kaponir:dev\n")
        self.assertIsNone(install.existing_project(self.work))

    def test_legacy_release_stops_before_creating_a_docker_project(self):
        self.archive(self.work)
        manifest = install.verify_manifest(self.work)

        def legacy(doc, work):
            fake = work / "kaponir"
            fake.write_text("#!/bin/sh\nexit 2\n")
            fake.chmod(0o700)
            return fake

        base = self.work / "install"
        previous = os.umask(0o077)
        self.addCleanup(os.umask, previous)
        with (
            patch.object(sys, "argv", ["install.py", "--directory", str(base)]),
            patch.object(install.shutil, "which", return_value="/usr/bin/test"),
            patch.object(install, "latest", return_value="1.0.4"),
            patch.object(install, "signed_manifest", return_value=manifest),
            patch.object(install, "download_cli", side_effect=legacy),
            self.assertRaisesRegex(ValueError, "predates"),
        ):
            install.main()
        self.assertEqual([p.name for p in base.iterdir()], [".install.lock"])

    def test_modified_cached_executable_is_rejected_offline(self):
        bundle = self.work / "bootstrap"
        bundle.mkdir()
        self.archive(bundle)
        binary = bundle / "kaponir"
        binary.write_bytes(b"replacement")
        self.assertEqual(
            install.file_digest(binary), hashlib.sha256(b"replacement").hexdigest()
        )
        previous = os.umask(0o077)
        self.addCleanup(os.umask, previous)
        with (
            patch.object(sys, "argv", ["install.py", "--directory", str(self.work)]),
            patch.object(install.shutil, "which", return_value="/usr/bin/test"),
            patch.object(install.platform, "machine", return_value="x86_64"),
            patch.object(install, "fetch") as fetch,
        ):
            with self.assertRaisesRegex(ValueError, "differs from the signed release"):
                install.main()
            fetch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
