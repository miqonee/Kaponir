#!/usr/bin/env python3
"""Prepare unsigned Community release metadata offline. Does not sign, publish or install anything."""

import argparse
import hashlib
import json
import os
import re
import stat
from pathlib import Path

ARCHES = {"amd64": 62, "arm64": 183}
ASSET_PREFIX = "https://github.com/miqonee/Kaponir/releases/download"
STABLE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
HEX = re.compile(r"[0-9a-f]{40}")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
U32_MAX = (1 << 32) - 1
U64_MAX = (1 << 64) - 1
MAX_BINARY_BYTES = 128 * 1024 * 1024


def digest_binary(path: Path, architecture: str) -> tuple[str, int]:
    # Run in a trusted, quiescent Linux staging directory. Never follow a
    # replacement symlink or block on a non-regular file while opening it.
    initial = path.lstat()
    if not stat.S_ISREG(initial.st_mode) or not 64 <= initial.st_size <= MAX_BINARY_BYTES:
        raise ValueError(f"{path.name}: expected a regular ELF file (64 bytes to 128 MiB)")
    def fingerprint(st):
        return (st.st_dev, st.st_ino, st.st_mode, st.st_size, st.st_mtime_ns, st.st_ctime_ns)

    flags = os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW
    with os.fdopen(os.open(path, flags), "rb") as stream:
        if fingerprint(os.fstat(stream.fileno())) != fingerprint(initial):
            raise ValueError(f"{path.name}: file changed before hashing")
        header = stream.read(64)
        if (
            len(header) != 64
            or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[16:18], "little") not in (2, 3)
            or int.from_bytes(header[18:20], "little") != ARCHES[architecture]
        ):
            raise ValueError(f"{path.name}: expected a little-endian 64-bit {architecture} ELF executable")
        digest = hashlib.sha256(header)
        size = len(header)
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            size += len(block)
            if size > MAX_BINARY_BYTES:
                raise ValueError(f"{path.name}: binary exceeds size limit")
            digest.update(block)
        if (size != initial.st_size or fingerprint(initial) != fingerprint(os.fstat(stream.fileno()))
                or fingerprint(initial) != fingerprint(path.lstat())):
            raise ValueError(f"{path.name}: file changed while hashing")
    return digest.hexdigest(), size


def manifest(*, version, git_sha, data_compat, artifact_dir, proxy_digest, worker_digest):
    if not STABLE.fullmatch(version) or any(int(part) > U64_MAX for part in version.split(".")):
        raise ValueError("version must be stable SemVer, without v")
    if not HEX.fullmatch(git_sha):
        raise ValueError("git SHA must be 40 lowercase hex digits")
    if type(data_compat) is not int or not 1 <= data_compat <= U32_MAX:
        raise ValueError("data compatibility epoch must be a positive u32")
    images = {}
    for component, digest in (("proxy", proxy_digest), ("worker", worker_digest)):
        if not DIGEST.fullmatch(digest):
            raise ValueError(f"{component}: expected an OCI sha256 digest")
        images[component] = f"ghcr.io/miqonee/kaponir-{component}@{digest}"

    binaries = []
    for architecture in ARCHES:
        filename = f"kaponir-linux-{architecture}"
        sha256, size = digest_binary(artifact_dir / filename, architecture)
        binaries.append({
            "os": "linux",
            "arch": architecture,
            "url": f"{ASSET_PREFIX}/v{version}/{filename}",
            "sha256": sha256,
            "size": size,
        })
    return {
        "schema": 1,
        "version": version,
        "git_sha": git_sha,
        "data_compat": data_compat,
        "binaries": binaries,
        "images": images,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--git-sha", required=True)
    parser.add_argument("--data-compat", required=True, type=int)
    parser.add_argument("--artifact-dir", required=True, type=Path)
    parser.add_argument("--proxy-digest", required=True)
    parser.add_argument("--worker-digest", required=True)
    args = parser.parse_args()
    if not hasattr(os, 'O_NOFOLLOW') or not hasattr(os, 'O_NONBLOCK'):
        parser.error('preparing manifest artifacts requires a POSIX/Linux release host')
    try:
        payload = manifest(**vars(args))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(payload, sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
