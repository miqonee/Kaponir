#!/usr/bin/env python3
"""Offline, unsigned one-platform QA fixture manifest. Not the production release packager."""

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import unittest
import sys

from fixture_transport import ASSET_HOST, BASE, MAX_BYTES, SEMVER

SHA = re.compile(r"[a-f0-9]{40}")
DIGEST = re.compile(r"sha256:[a-f0-9]{64}")
ELF_ARCH = {62: "amd64", 183: "arm64"}


def elf_fingerprint(path):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), "rb") as f:
        info = os.fstat(f.fileno())
        if not stat.S_ISREG(info.st_mode) or not 64 <= info.st_size <= MAX_BYTES:
            raise ValueError("fixture ELF must be a regular file of 64 bytes to 128 MiB")
        first = f.read(64)
        if len(first) != 64 or first[:7] != b"\x7fELF\x02\x01\x01" or int.from_bytes(first[16:18], "little") not in (2, 3):
            raise ValueError("fixture must be a Linux executable ELF")
        arch = ELF_ARCH.get(int.from_bytes(first[18:20], "little"))
        if arch is None:
            raise ValueError("fixture must use the AMD64 or ARM64 ELF architecture")
        h = hashlib.sha256(first)
        size = len(first)
        for block in iter(lambda: f.read(256 * 1024), b""):
            size += len(block)
            if size > info.st_size:
                raise ValueError("fixture grew while hashing")
            h.update(block)
        closing = os.fstat(f.fileno())
        if size != info.st_size or (closing.st_mtime_ns, closing.st_ctime_ns) != (info.st_mtime_ns, info.st_ctime_ns):
            raise ValueError("fixture changed while hashing")
        return arch, size, h.hexdigest()


def manifest(tag, git_sha, epoch, binary, images):
    if not SEMVER.fullmatch(tag) or any(int(v) >= 2**64 for v in tag[1:].split(".")):
        raise ValueError("expected an unsigned QA candidate in stable vX.Y.Z format")
    if not SHA.fullmatch(git_sha) or type(epoch) is not int or not 1 <= epoch < 2**32:
        raise ValueError("expected a full source commit SHA and positive u32 compatibility epoch")
    if len(images) != 2 or not all(DIGEST.fullmatch(v) for v in images):
        raise ValueError("expect a proxy and a worker OCI digest")
    arch, size, sha = elf_fingerprint(binary)
    if binary.name != f"kaponir-linux-{arch}":
        raise ValueError("name the QA asset according to the verified architecture")
    return {"schema": 1, "version": tag[1:], "git_sha": git_sha, "data_compat": epoch,
            "binaries": [{"os": "linux", "arch": arch,
                          "url": f"https://{ASSET_HOST}{BASE}{tag}/{binary.name}",
                          "sha256": sha, "size": size}],
            "images": dict(zip(("proxy","worker"), (
              f"ghcr.io/miqonee/kaponir-{name}@{digest}" for name,digest in zip(("proxy","worker"),images)
            )))}


class FixtureTest(unittest.TestCase):
    def test_exact_hash_url_and_arch_without_executing_or_signing(self):
        with tempfile.TemporaryDirectory() as d:
            f=Path(d)/"kaponir-linux-amd64"
            elf=bytearray(64)
            elf[:7]=b"\x7fELF\x02\x01\x01"
            elf[16]=3
            elf[18]=62
            f.write_bytes(elf)
            opts=["v91.1.0", "a"*40, 1, f, ["sha256:"+"0"*64,"sha256:"+"1"*64]]
            item=manifest(*opts)["binaries"][0]
            self.assertEqual(item["arch"],"amd64")
            self.assertEqual(item["url"], "https://github.com/miqonee/Kaponir/releases/download/v91.1.0/kaponir-linux-amd64")
            self.assertEqual(item["size"],64)
            self.assertEqual(item["sha256"],hashlib.sha256(elf).hexdigest())
            f.write_bytes(b"not an ELF")
            with self.assertRaises(ValueError):
                manifest(*opts)


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0]], verbosity=2)
