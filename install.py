#!/usr/bin/env python3
"""Install the signed Kaponir Community Compose release on a Linux Docker host."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

REPO = "miqonee/Kaponir"
DOWNLOADS = f"https://github.com/{REPO}/releases/download"
PUBLIC_KEY = "945515418714be06c5cd74c73ff9b4d85c867e1dc590d0aa7391fbdad2a71379"
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
ARCHES = {"x86_64": "amd64", "aarch64": "arm64"}
MANIFEST = "kaponir-update.json"
PINNED_PROXY = re.compile(
    rb"(?m)^\s*image:[ \t]*[\"']?ghcr\.io/miqonee/kaponir-proxy@sha256:[0-9a-f]{64}[\"']?[ \t]*(?:#[^\n]*)?$"
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fetch(url, path, limit):
    request = urllib.request.Request(
        url, headers={"User-Agent": "Kaponir-Community-installer"}
    )
    digest = hashlib.sha256()
    size = 0
    with urllib.request.urlopen(request, timeout=45) as src, path.open("xb") as out:
        require(
            src.geturl().startswith("https://"), "The release download requires HTTPS."
        )
        while chunk := src.read(1 << 20):
            size += len(chunk)
            require(size <= limit, "Release download exceeds the expected size.")
            digest.update(chunk)
            out.write(chunk)
    return size, digest.hexdigest()


def latest(work):
    meta = work / "latest.json"
    fetch(f"https://api.github.com/repos/{REPO}/releases/latest", meta, 2 << 20)
    release = json.loads(meta.read_bytes())
    tag = release["tag_name"]
    require(
        release["draft"] is False
        and release["prerelease"] is False
        and isinstance(tag, str)
        and tag.startswith("v")
        and VERSION.fullmatch(tag[1:]),
        "Expected a stable Community release.",
    )
    return tag[1:]


def signed_manifest(version, work):
    require(VERSION.fullmatch(version), "Invalid stable release version.")
    base = f"{DOWNLOADS}/v{version}"
    for name, limit in ((MANIFEST, 65536), (MANIFEST + ".sig", 64)):
        fetch(f"{base}/{name}", work / name, limit)
    return verify_manifest(work, version)


def verify_manifest(work, version=None):
    message, signature = work / MANIFEST, work / (MANIFEST + ".sig")
    require(
        message.is_file()
        and not message.is_symlink()
        and message.stat().st_size <= 65536,
        "Invalid Community release manifest.",
    )
    require(
        signature.is_file()
        and not signature.is_symlink()
        and signature.stat().st_size == 64,
        "Invalid release signature length.",
    )
    verified = subprocess.run(
        [
            "openssl",
            "pkeyutl",
            "-verify",
            "-rawin",
            "-pubin",
            "-keyform",
            "DER",
            "-inkey",
            "/dev/stdin",
            "-in",
            message,
            "-sigfile",
            signature,
        ],
        input=bytes.fromhex("302a300506032b6570032100" + PUBLIC_KEY),
        capture_output=True,
        check=False,
        timeout=15,
    )
    require(
        verified.returncode == 0,
        "The Community release signature could not be verified.",
    )
    manifest = json.loads(message.read_bytes())
    require(
        type(manifest["schema"]) is int
        and manifest["schema"] == 1
        and VERSION.fullmatch(manifest["version"])
        and version in (None, manifest["version"]),
        "Unexpected signed release identity.",
    )
    for role in ("proxy", "worker"):
        require(
            re.fullmatch(
                rf"ghcr\.io/miqonee/kaponir-{role}@sha256:[0-9a-f]{{64}}",
                manifest["images"][role],
            ),
            f"Invalid signed {role} image.",
        )
    return manifest


def binary_asset(manifest):
    arch = ARCHES.get(platform.machine())
    require(arch, "Community releases support Linux amd64 and arm64.")
    name = f"kaponir-linux-{arch}"
    url = f"{DOWNLOADS}/v{manifest['version']}/{name}"
    assets = [
        a for a in manifest["binaries"] if a["os"] == "linux" and a["arch"] == arch
    ]
    require(
        len(assets) == 1 and assets[0]["url"] == url,
        "Missing signed Linux binary for this host.",
    )
    asset = assets[0]
    require(
        type(asset["size"]) is int and 0 < asset["size"] <= 512 << 20,
        "Invalid binary size.",
    )
    require(re.fullmatch(r"[0-9a-f]{64}", asset["sha256"]), "Invalid binary checksum.")
    return asset


def download_cli(manifest, work):
    asset = binary_asset(manifest)
    binary = work / "kaponir"
    require(
        fetch(asset["url"], binary, asset["size"]) == (asset["size"], asset["sha256"]),
        "Downloaded binary does not match the signed release.",
    )
    binary.chmod(0o700)
    require(
        subprocess.check_output([binary, "--version"], text=True, timeout=15).strip()
        == "kaponir " + manifest["version"],
        "The signed binary reported the wrong version.",
    )
    return binary


def existing_project(directory):
    found = []
    for name in (
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ):
        file = directory / name
        if file.is_file() and not file.is_symlink() and file.stat().st_size <= 2 << 20:
            contents = file.read_bytes()
            if PINNED_PROXY.search(contents) and not re.search(
                rb"(?m)^\s*build:", contents
            ):
                found.append(file)
    require(
        len(found) <= 1,
        "More than one signed Compose descriptor in this directory. Choose the project explicitly with update-agent enroll.",
    )
    return found[0] if found else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--directory",
        type=Path,
        help="Location for a fresh or previously installed Community stack",
    )
    parser.add_argument(
        "--port",
        type=int,
        help="Local UI port (normally 8787, or a free port if occupied)",
    )
    args = parser.parse_args()
    require(
        sys.platform == "linux" and platform.machine() in ARCHES,
        "Run on Linux amd64/arm64, or in Linux under WSL2.",
    )
    require(
        shutil.which("docker"),
        "Start Docker with the Compose v2 plugin and run the same command again.",
    )
    require(shutil.which("openssl"), "OpenSSL with Ed25519 support is required.")
    if args.port is not None:
        require(0 < args.port < 65536, "Invalid local UI port.")
    os.umask(0o077)
    cwd = Path.cwd()
    existing = None
    if args.directory is not None:
        root = args.directory.expanduser().absolute()
    elif (cwd / "bootstrap" / MANIFEST).is_file() and (
        cwd / "compose-installation.json"
    ).is_file():
        root = cwd
    else:
        existing = existing_project(cwd)
        root = (
            cwd / ".kaponir-community-installer"
            if existing
            else Path.home() / ".local/share/kaponir-community"
        )
    require(
        not existing or args.port is None,
        "An existing project keeps its published port.",
    )
    require(
        root.resolve() == root,
        "Choose a Linux installation directory without symlinks.",
    )
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(
        root.stat().st_uid == os.geteuid() and not root.stat().st_mode & 0o077,
        f"Choose a private directory owned by your user (0700): {root}",
    )
    for parent in root.parents:
        info = parent.stat()
        sticky_tmp = (
            parent == Path("/tmp") and info.st_uid == 0 and info.st_mode & stat.S_ISVTX
        )
        require(
            info.st_uid in (0, os.geteuid())
            and (not info.st_mode & 0o022 or sticky_tmp),
            f"Installation directory has an untrusted parent: {parent}",
        )
    import fcntl

    lock_fd = os.open(
        root / ".install.lock", os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW, 0o600
    )
    with os.fdopen(lock_fd, "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        bundle = root / "bootstrap"
        binary = bundle / "kaponir"
        trust = bundle / "community-ed25519.hex"
        # A rerun always resumes the original installation. The panel owns subsequent upgrades.
        if bundle.exists():
            require(bundle.resolve() == bundle, "Unexpected host CLI directory.")
            asset = binary_asset(verify_manifest(bundle))
            require(
                binary.is_file()
                and not binary.is_symlink()
                and binary.stat().st_size == asset["size"]
                and file_digest(binary) == asset["sha256"],
                "Installed host CLI differs from the signed release.",
            )
            require(
                not trust.is_symlink() and trust.read_text().strip() == PUBLIC_KEY,
                "Unexpected installation trust key.",
            )
        else:
            require(
                all(
                    p.name == ".install.lock" or p.name.startswith(".bootstrap-")
                    for p in root.iterdir()
                ),
                f"Directory already contains another installation. Choose an empty --directory: {root}",
            )
            with tempfile.TemporaryDirectory(
                dir=root, prefix=".bootstrap-"
            ) as temporary:
                work = Path(temporary)
                version = latest(work)
                print(f"Checking signed Kaponir Community v{version}…", flush=True)
                manifest = signed_manifest(version, work)
                candidate = download_cli(manifest, work)
                supported = subprocess.run(
                    [candidate, "update-agent", "install", "--help"],
                    capture_output=True,
                    timeout=15,
                    check=False,
                )
                require(
                    supported.returncode == 0,
                    f"Published v{version} predates one-command web updates. The new installer requires a release containing the web updater.",
                )
                ready = work / "ready"
                ready.mkdir()
                for name in (MANIFEST, MANIFEST + ".sig"):
                    os.replace(work / name, ready / name)
                (ready / trust.name).write_text(PUBLIC_KEY + "\n")
                os.replace(candidate, ready / "kaponir")
                os.replace(ready, bundle)
        command = [binary, "update-agent", "install", "--directory", root]
        if existing:
            command.extend(["--existing-compose", existing])
        if args.port is not None:
            command.extend(["--port", str(args.port)])
        env = dict(os.environ)
        env["KAPONIR_UPDATE_TRUST_KEY"] = str(trust)
        subprocess.run(command, check=True, env=env)


def file_digest(path):
    digest = hashlib.sha256()
    with path.open("rb") as data:
        while chunk := data.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


if __name__ == "__main__":
    try:
        main()
    except (
        KeyError,
        TypeError,
        ValueError,
        OSError,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"Kaponir Community: {error}")
