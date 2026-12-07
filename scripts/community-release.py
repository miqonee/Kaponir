"""Sign, verify and publish the exact Community release bundle prepared by CI."""

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
REPO = "miqonee/Kaponir"
MANIFEST = "kaponir-update.json"
SIGNATURE = MANIFEST + ".sigstore.json"
ASSETS = (MANIFEST, SIGNATURE, "kaponir-linux-amd64", "kaponir-linux-arm64")


def require(ok, message):
    if not ok:
        raise ValueError(message)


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


def verify_attestation(folder, version, sha):
    # Use exactly the bootstrap installer's policy for release read-back.
    spec = importlib.util.spec_from_file_location(
        "community_installer", ROOT / "install.py"
    )
    installer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(installer)
    installer.verify_attestation(
        "gh", folder / MANIFEST, folder / SIGNATURE, version, sha
    )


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


def verify_public(tag, sha, epoch):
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
        verify_attestation(folder, tag[1:], sha)


def draft_assets(release_id, tag, sha):
    # The tag and list endpoints can lag just after GitHub creates a draft.
    draft = json.loads(gh("api", f"repos/{REPO}/releases/{release_id}"))
    require(
        draft["id"] == release_id
        and draft["tag_name"] == tag
        and draft["target_commitish"] == sha
        and draft["draft"]
        and not draft["prerelease"]
        and f"<!-- kaponir-community {sha} -->" in (draft["body"] or ""),
        "expected the workflow-owned draft for this tag and revision",
    )
    assets = {item["name"]: item for item in draft["assets"]}
    require(set(assets) <= set(ASSETS), "unexpected assets in the release draft")
    return assets


def publish(folder, tag, sha, epoch):
    marker = f"<!-- kaponir-community {sha} -->"
    current = release(tag)
    if current and not current["draft"]:
        verify_public(tag, sha, epoch)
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
    release_id = current["id"]
    expected = {
        name: ("uploaded", (folder / name).stat().st_size, digest(folder / name))
        for name in ASSETS
    }
    for name in ASSETS:
        asset = draft_assets(release_id, tag, sha).get(name)
        if asset:
            if (asset["state"], asset["size"], asset.get("digest")) == expected[name]:
                continue
            gh(
                "api",
                "--method",
                "DELETE",
                f"repos/{REPO}/releases/assets/{asset['id']}",
            )
        gh(
            "api",
            "--method",
            "POST",
            f"https://uploads.github.com/repos/{REPO}/releases/{release_id}/assets?name={name}",
            "-H",
            "Content-Type: application/octet-stream",
            "-H",
            f"Content-Length: {expected[name][1]}",
            "--input",
            folder / name,
        )
    uploaded = draft_assets(release_id, tag, sha)
    require(
        {n: (a["state"], a["size"], a.get("digest")) for n, a in uploaded.items()}
        == expected,
        "uploaded assets failed verification",
    )
    # GitHub selects latest by release version and creation date, including out-of-order release jobs.
    gh(
        "api",
        "--method",
        "PATCH",
        f"repos/{REPO}/releases/{release_id}",
        "-F",
        "draft=false",
        "-f",
        "make_latest=legacy",
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "action", choices=("already-published", "verify-package", "publish")
    )
    parser.add_argument("directory", nargs="?", type=Path)
    args = parser.parse_args()
    version, sha, epoch = (
        os.environ[k] for k in ("VERSION", "RELEASE_SHA", "DATA_COMPAT")
    )
    tag = "v" + version
    if args.action == "already-published":
        current = release(tag)
        published = bool(current and not current["draft"])
        if published:
            verify_public(tag, sha, epoch)
        print("true" if published else "false")
        return
    folder = args.directory
    manifest = verify_package(folder, version, sha, epoch)
    if args.action == "publish":
        current_sha = (
            gh("api", f"repos/{REPO}/commits/{tag}", "--jq", ".sha").decode().strip()
        )
        require(current_sha == sha, "release tag changed since this build started")
        verify_attestation(folder, tag[1:], sha)
        for ref in manifest["images"].values():
            subprocess.run(
                ["docker", "buildx", "imagetools", "inspect", ref],
                check=True,
                stdout=subprocess.DEVNULL,
            )
        publish(folder, tag, sha, epoch)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Community release failed: {error}") from None
