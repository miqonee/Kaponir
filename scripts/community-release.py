"""Sign, verify and publish the exact Community release bundle prepared by CI."""

import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TRUST = ROOT / "deploy/community-trust"
REPO = "miqonee/Kaponir"
MANIFEST = "kaponir-update.json"
SIGNATURE = MANIFEST + ".sig"
ASSETS = (MANIFEST, SIGNATURE, "kaponir-linux-amd64", "kaponir-linux-arm64")
PUBLIC_PREFIX = bytes.fromhex("302a300506032b6570032100")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def openssl(*args, stdin=None):
    return subprocess.run(
        ["openssl", *args], input=stdin, check=True, capture_output=True
    ).stdout


def verify_signature(key_hex, message, signature):
    require(
        bool(re.fullmatch("[a-f0-9]{64}", key_hex)),
        "expected a 32-byte Ed25519 public key in lowercase hex",
    )
    require(signature.stat().st_size == 64, "expected a 64-byte raw Ed25519 signature")
    with tempfile.TemporaryDirectory() as work:
        key = Path(work) / "public.der"
        key.write_bytes(PUBLIC_PREFIX + bytes.fromhex(key_hex))
        openssl(
            "pkeyutl",
            "-verify",
            "-rawin",
            "-pubin",
            "-keyform",
            "DER",
            "-inkey",
            key,
            "-in",
            message,
            "-sigfile",
            signature,
        )


def public_key():
    key = (TRUST / "community-ed25519.hex").read_text(encoding="ascii").strip()
    verify_signature(key, TRUST / "v1.0.4.json", TRUST / "v1.0.4.sig")
    return key


def verify_package(folder, version, sha, epoch):
    spec = importlib.util.spec_from_file_location(
        "community_manifest", ROOT / "scripts/community-release-manifest.py"
    )
    generator = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(generator)
    manifest = json.loads((folder / MANIFEST).read_bytes())
    images = manifest["images"]
    expected = generator.manifest(
        version=version,
        git_sha=sha,
        data_compat=int(epoch),
        artifact_dir=folder,
        proxy_digest=images["proxy"].removeprefix("ghcr.io/miqonee/kaponir-proxy@"),
        worker_digest=images["worker"].removeprefix("ghcr.io/miqonee/kaponir-worker@"),
    )
    require(
        manifest == expected, "manifest does not match the tagged revision and binaries"
    )
    return manifest


def sign(folder, key):
    secret = os.environ.pop("COMMUNITY_SIGNING_KEY", "")
    passphrase = os.environ.pop("COMMUNITY_SIGNING_PASSPHRASE", "").encode()
    require(secret, "configure the signing environment first")
    sign_with_material(folder, key, base64.b64decode(secret, validate=True), passphrase)


def sign_with_material(folder, key, der, passphrase):
    password_input = passphrase + b"\n"
    with tempfile.TemporaryDirectory() as work:
        private = Path(work) / "release.der"
        with private.open("xb") as out:
            if os.name == "posix":
                os.fchmod(out.fileno(), 0o600)
            out.write(der)
        try:
            pub = openssl(
                "pkey",
                "-inform",
                "DER",
                "-in",
                private,
                "-passin",
                "stdin",
                "-pubout",
                "-outform",
                "DER",
                stdin=password_input,
            )
        except subprocess.CalledProcessError:
            raise ValueError(
                "cannot open the signing key with the configured environment credentials"
            ) from None
        require(
            pub == PUBLIC_PREFIX + bytes.fromhex(key),
            "signing secret and verified public key differ",
        )
        openssl(
            "pkeyutl",
            "-sign",
            "-rawin",
            "-keyform",
            "DER",
            "-inkey",
            private,
            "-passin",
            "stdin",
            "-in",
            folder / MANIFEST,
            "-out",
            folder / SIGNATURE,
            stdin=password_input,
        )
    verify_signature(key, folder / MANIFEST, folder / SIGNATURE)


def gh(*args):
    return subprocess.check_output(["gh", *map(str, args)])


def release(tag):
    route = f"repos/{REPO}/releases/tags/{tag}"
    result = subprocess.run(["gh", "api", route], capture_output=True)
    if result.returncode and b"HTTP 404" in result.stderr:
        # GitHub's tag endpoint can omit drafts. The authenticated releases
        # list also contains this repository's unpublished releases.
        pages = json.loads(
            gh("api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100")
        )
        current = next(
            (item for page in pages for item in page if item["tag_name"] == tag), None
        )
    else:
        result.check_returncode()
        current = json.loads(result.stdout)
    if current:
        require(not current.get("prerelease"), "the stable tag belongs to a prerelease")
    return current


def digest(path):
    with path.open("rb") as f:
        return "sha256:" + hashlib.file_digest(f, "sha256").hexdigest()


def verify_public(tag, key, sha, epoch):
    with tempfile.TemporaryDirectory() as work:
        folder = Path(work)
        for name in ASSETS:
            gh(
                "release",
                "download",
                tag,
                "--repo",
                REPO,
                "--pattern",
                name,
                "-D",
                folder,
            )
        verify_package(folder, tag[1:], sha, epoch)
        verify_signature(key, folder / MANIFEST, folder / SIGNATURE)


def publish(folder, tag, sha, epoch, key):
    marker = f"<!-- kaponir-community {sha} -->"
    current = release(tag)
    if current and not current["draft"]:
        verify_public(tag, key, sha, epoch)
        return
    if not current:
        notes = json.loads(
            gh(
                "api",
                f"repos/{REPO}/releases/generate-notes",
                "-f",
                f"tag_name={tag}",
                "-f",
                f"target_commitish={sha}",
            )
        )["body"]
        current = json.loads(
            gh(
                "api",
                f"repos/{REPO}/releases",
                "-f",
                f"tag_name={tag}",
                "-f",
                f"target_commitish={sha}",
                "-f",
                f"name=Kaponir Community {tag}",
                "-f",
                "body=" + notes + "\n\n" + marker,
                "-F",
                "draft=true",
            )
        )
    require(
        current["draft"] and marker in (current["body"] or ""),
        "an existing draft belongs to another release process",
    )
    existing = {item["name"]: item for item in current["assets"]}
    require(set(existing) <= set(ASSETS), "unexpected assets in the release draft")
    for name in ASSETS:
        if name in existing and existing[name].get("digest") == digest(folder / name):
            continue
        # Only this workflow-owned, unpublished draft can be resumed.
        fresh = release(tag)
        require(
            fresh and fresh["id"] == current["id"] and fresh["draft"],
            "draft changed while uploading",
        )
        gh("release", "upload", tag, folder / name, "--repo", REPO, "--clobber")
    complete = release(tag)
    require(
        complete and complete["id"] == current["id"] and complete["draft"],
        "expected the same draft",
    )
    uploaded = {item["name"]: item for item in complete["assets"]}
    require(
        set(uploaded) == set(ASSETS)
        and all(
            uploaded[n]["size"] == (folder / n).stat().st_size
            and uploaded[n].get("digest") == digest(folder / n)
            for n in ASSETS
        ),
        "uploaded assets failed verification",
    )
    # GitHub selects latest by release version and creation date, including out-of-order release jobs.
    gh(
        "api",
        "--method",
        "PATCH",
        f"repos/{REPO}/releases/{complete['id']}",
        "-F",
        "draft=false",
        "-f",
        "make_latest=legacy",
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "action", choices=("verify-root", "already-published", "sign", "publish")
    )
    parser.add_argument("directory", nargs="?", type=Path)
    args = parser.parse_args()
    key = public_key()
    if args.action == "verify-root":
        print(key)
        return
    version, sha, epoch = (
        os.environ[k] for k in ("VERSION", "RELEASE_SHA", "DATA_COMPAT")
    )
    tag = "v" + version
    if args.action == "already-published":
        current = release(tag)
        published = bool(current and not current["draft"])
        if published:
            verify_public(tag, key, sha, epoch)
        print("true" if published else "false")
        return
    folder = args.directory
    manifest = verify_package(folder, version, sha, epoch)
    if args.action == "sign":
        sign(folder, key)
    else:
        verify_signature(key, folder / MANIFEST, folder / SIGNATURE)
        for ref in manifest["images"].values():
            subprocess.run(
                ["docker", "buildx", "imagetools", "inspect", ref],
                check=True,
                stdout=subprocess.DEVNULL,
            )
        publish(folder, tag, sha, epoch, key)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Community release failed: {error}") from None
