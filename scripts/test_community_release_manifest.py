import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

spec = importlib.util.spec_from_file_location(
    "manifest", Path(__file__).with_name("community-release-manifest.py")
)
module = importlib.util.module_from_spec(spec)
assert spec.loader
spec.loader.exec_module(module)


class CommunityReleaseManifestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.options = {
            "artifact_dir": self.directory,
            "version": "1.2.3",
            "git_sha": "a" * 40,
            "data_compat": 1,
            "proxy_digest": "sha256:" + "6" * 64,
            "worker_digest": "sha256:" + "7" * 64,
        }
        for architecture, machine in module.ARCHES.items():
            data = bytearray(76)
            data[:7] = b"\x7fELF\x02\x01\x01"
            data[16:18] = (3).to_bytes(2, "little")
            data[18:20] = machine.to_bytes(2, "little")
            (self.directory / f"kaponir-linux-{architecture}").write_bytes(data)

    def test_exact_urls_and_digest_pins(self):
        payload = module.manifest(**self.options)
        self.assertEqual(payload["schema"], 1)
        self.assertEqual(payload["data_compat"], 1)
        self.assertEqual(payload["images"]["proxy"], "ghcr.io/miqonee/kaponir-proxy@sha256:" + "6" * 64)
        for asset in payload["binaries"]:
            expected = f'kaponir-linux-{asset["arch"]}'
            self.assertEqual(asset["url"], "https://github.com/miqonee/Kaponir/releases/download/v1.2.3/" + expected)
            raw = (self.directory / expected).read_bytes()
            self.assertEqual(asset["sha256"], hashlib.sha256(raw).hexdigest())
            self.assertEqual(asset["size"], len(raw))

    def test_rejects_malformed_metadata(self):
        for key, value in (
            ("version", "v1.2.3"), ("version", "01.2.3"), ("version", "1.2.3-rc.1"),
            ("version", "1.2.3+build"), ("version", "1.2.18446744073709551616"),
            ("git_sha", "A" * 40), ("data_compat", 0), ("data_compat", 1 << 32),
            ("data_compat", True), ("data_compat", 1.5),
            ("proxy_digest", "latest"), ("worker_digest", "sha256:" + "d" * 63),
        ):
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                module.manifest(**(self.options | {key: value}))

    def test_rejects_wrong_architecture(self):
        amd64 = self.directory / "kaponir-linux-amd64"
        (self.directory / "kaponir-linux-arm64").write_bytes(amd64.read_bytes())
        with self.assertRaisesRegex(ValueError, "arm64 ELF executable"):
            module.manifest(**self.options)

    def test_rejects_symlink_even_to_valid_asset(self):
        amd64 = self.directory / "kaponir-linux-amd64"
        renamed = amd64.rename(self.directory / "real-binary")
        amd64.symlink_to(renamed)
        with self.assertRaisesRegex(ValueError, "regular ELF file"):
            module.manifest(**self.options)

    def cli(self):
        args = [sys.executable, '-I', '-B', module.__file__]
        for key, value in self.options.items():
            args.extend(['--' + key.replace('_', '-'), str(value)])
        return subprocess.run(args, capture_output=True, check=False, timeout=5)

    def test_cli_is_deterministic_read_only_and_compatible(self):
        def hashes():
            return {p.name: hashlib.sha256(p.read_bytes()).digest() for p in self.directory.iterdir()}
        before = hashes()
        first, second = self.cli(), self.cli()
        self.assertEqual((first.returncode, second.returncode), (0, 0))
        self.assertEqual(first.stdout, second.stdout)
        self.assertEqual(json.loads(first.stdout), module.manifest(**self.options))
        self.assertEqual(hashes(), before)

    def test_missing_second_binary_emits_no_partial_manifest(self):
        (self.directory / 'kaponir-linux-arm64').unlink()
        result = self.cli()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b'')

    def test_fails_closed_for_wrong_elf_and_oversize(self):
        amd64 = self.directory / 'kaponir-linux-amd64'
        amd64.write_bytes(b'NOELF' + b'\x00' * 70)
        with self.assertRaisesRegex(ValueError, 'ELF executable'):
            module.manifest(**self.options)
        with mock.patch.object(module, 'MAX_BINARY_BYTES', 70):
            with self.assertRaisesRegex(ValueError, 'regular ELF file'):
                module.manifest(**self.options)

    def test_metadata_change_is_rejected(self):
        amd64 = self.directory / 'kaponir-linux-amd64'
        old = amd64.stat()
        with mock.patch.object(module.os, 'fstat', side_effect=[old, (self.directory / 'kaponir-linux-arm64').stat()]):
            with self.assertRaisesRegex(ValueError, 'changed while hashing'):
                module.digest_binary(amd64, 'amd64')


if __name__ == "__main__":
    unittest.main()
