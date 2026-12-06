"""One-time setup for a repository administrator, run on the machine holding the release key."""

import argparse
import base64
import getpass
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import warnings

spec = importlib.util.spec_from_file_location(
    "community_release", Path(__file__).with_name("community-release.py")
)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
REPO = release.REPO
BASE = "repos/" + REPO
TAG_RULE = "Kaponir Community - create release tags"


def private_der(raw):
    # Strip PEM armor without opening a protected PKCS#8.
    if raw.startswith(b"-----BEGIN"):
        lines = raw.strip().splitlines()
        if lines[0] not in (
            b"-----BEGIN PRIVATE KEY-----",
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----",
        ) or lines[-1] != lines[0].replace(b"BEGIN", b"END", 1):
            return None
        return base64.b64decode(b"".join(lines[1:-1]), validate=True)
    if re.fullmatch(rb"[a-fA-F0-9]{64}", raw.strip()):
        raw = bytes.fromhex(raw.decode().strip())
    if len(raw) == 32:
        return bytes.fromhex("302e020100300506032b657004220420") + raw
    return raw if raw.startswith(b"\x30") else None


def signing_material(path, public):
    """Return one PKCS#8 and whether the signing job will need a passphrase."""
    files = sorted(path.iterdir()) if path.is_dir() else [path]
    candidates = set()
    for file in files:
        if file.is_symlink() or not file.is_file() or file.stat().st_size > 16384:
            continue
        try:
            raw = file.read_bytes()
            if raw == bytes.fromhex(public) or raw.strip().lower() == public.encode(
                "ascii"
            ):
                continue
            der = private_der(raw)
            if der is None:
                continue
            # Inspect only ASN.1 field types. EncryptedPrivateKeyInfo contains an
            # AlgorithmIdentifier and an OCTET STRING. Plain PrivateKeyInfo starts with a version.
            layout = release.openssl("asn1parse", "-inform", "DER", stdin=der)
            fields = [line for line in layout.splitlines() if b":d=1 " in line]
            if (
                len(fields) == 2
                and b"cons: SEQUENCE" in fields[0]
                and b"prim: OCTET STRING" in fields[1]
            ):
                candidates.add((der, True))
            elif fields and b"prim: INTEGER" in fields[0]:
                actual = release.openssl(
                    "pkey",
                    "-inform",
                    "DER",
                    "-passin",
                    "pass:",
                    "-pubout",
                    "-outform",
                    "DER",
                    stdin=der,
                )
                if actual == release.PUBLIC_PREFIX + bytes.fromhex(public):
                    candidates.add((der, False))
        except (ValueError, subprocess.CalledProcessError):
            continue
    release.require(
        candidates, "no matching Ed25519 private key or protected PKCS#8 found"
    )
    release.require(
        len(candidates) == 1,
        "multiple candidate keys found; specify the exact PKCS#8 file",
    )
    return candidates.pop()


def api(route, method="GET", body=None):
    command = ["gh", "api", "--method", method, BASE + route]
    if body is not None:
        command += ["--input", "-"]
    result = subprocess.check_output(
        command, input=None if body is None else json.dumps(body).encode()
    )
    return json.loads(result) if result else None


def configure(secret, passphrase):
    rules = api("/rulesets?per_page=100")

    def active_tag_rule(item):
        if item["target"] != "tag" or item["enforcement"] != "active":
            return False
        detail = api("/rulesets/" + str(item["id"]))
        refs = detail["conditions"]["ref_name"]
        return (
            "refs/tags/v*" in refs["include"]
            and not refs["exclude"]
            and {"deletion", "update"} <= {r["type"] for r in detail["rules"]}
        )

    release.require(
        any(active_tag_rule(r) for r in rules),
        "protect existing release tags against update and deletion first",
    )
    params = {
        "name": TAG_RULE,
        "target": "tag",
        "enforcement": "active",
        "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
        "bypass_actors": [
            {"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"}
        ],
        "rules": [{"type": "creation"}],
    }
    previous = next((r for r in rules if r["name"] == TAG_RULE), None)
    api(
        "/rulesets" + ("/" + str(previous["id"]) if previous else ""),
        "PUT" if previous else "POST",
        params,
    )
    for env in ("community-release-packages", "community-release-signing"):
        route = "/environments/" + env
        api(
            route,
            "PUT",
            {
                "wait_timer": 0,
                "reviewers": [],
                "deployment_branch_policy": {
                    "protected_branches": False,
                    "custom_branch_policies": True,
                },
            },
        )
        policies = api(route + "/deployment-branch-policies?per_page=100")[
            "branch_policies"
        ]
        if not any(p["name"] == "v*" and p["type"] == "tag" for p in policies):
            api(
                route + "/deployment-branch-policies",
                "POST",
                {"name": "v*", "type": "tag"},
            )
        for policy in policies:
            if (policy["type"], policy["name"]) != ("tag", "v*"):
                api(
                    route + "/deployment-branch-policies/" + str(policy["id"]), "DELETE"
                )

    set_signing_credentials(secret, passphrase)


def set_signing_credentials(secret, passphrase):
    def set_secret(name, value):
        subprocess.run(
            [
                "gh",
                "secret",
                "set",
                name,
                "--repo",
                REPO,
                "--env",
                "community-release-signing",
            ],
            input=value,
            check=True,
        )

    if passphrase is not None:
        set_secret("COMMUNITY_SIGNING_PASSPHRASE", passphrase)
    set_secret("COMMUNITY_SIGNING_KEY", base64.b64encode(secret))


def resume_signing(tag, secret, passphrase, public):
    version = r"(?:0|[1-9][0-9]*)"
    release.require(
        re.fullmatch(rf"v{version}\.{version}\.{version}", tag),
        "expected a stable vX.Y.Z tag",
    )
    sha = api("/commits/" + tag)["sha"]
    runs = api(
        f"/actions/workflows/community-release.yml/runs?event=push&branch={tag}&per_page=1"
    )["workflow_runs"]
    release.require(
        runs
        and runs[0]["head_sha"] == sha
        and runs[0]["head_branch"] == tag
        and runs[0]["status"] == "completed"
        and runs[0]["conclusion"] == "failure",
        f"expected a failed Community release run for {tag}",
    )
    run_id = runs[0]["id"]
    jobs = api(f"/actions/runs/{run_id}/jobs?filter=latest&per_page=100")["jobs"]
    release.require(
        any(job["name"] == "sign" and job["conclusion"] == "failure" for job in jobs),
        "this release did not fail in its signing job",
    )
    artifacts = api(f"/actions/runs/{run_id}/artifacts?per_page=100")["artifacts"]
    reusable = any(
        item["name"] == "community-unsigned" and not item["expired"]
        for item in artifacts
    )
    # Exercise the same signing and public-key checks as the protected job, using
    # a non-release message. No decrypted private key is written or exported.
    with tempfile.TemporaryDirectory() as work:
        probe = Path(work)
        (probe / release.MANIFEST).write_bytes(
            b"Kaponir Community signing credential check\n"
        )
        release.sign_with_material(probe, public, secret, passphrase or b"")
    set_signing_credentials(secret, passphrase)
    retry = "rerun-failed-jobs" if reusable else "rerun"
    api(f"/actions/runs/{run_id}/{retry}", "POST")
    print(
        f"Verified signing credentials and resumed https://github.com/{REPO}/actions/runs/{run_id}"
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "key_path", type=Path, nargs="?", help="release key file or directory"
    )
    mode = p.add_mutually_exclusive_group()
    mode.add_argument(
        "--check",
        action="store_true",
        help="verify the repository public key and the published v1.0.4 signature without accessing local private keys",
    )
    mode.add_argument(
        "--resume",
        metavar="vX.Y.Z",
        help="validate the local signing key and passphrase, refresh the signing secrets and retry a failed release",
    )
    args = p.parse_args()
    if not shutil.which("openssl") and os.name == "nt" and shutil.which("git"):
        bundled = Path(shutil.which("git")).resolve().parents[1] / "usr/bin"
        os.environ["PATH"] = str(bundled) + os.pathsep + os.environ["PATH"]
    public = release.public_key()
    print("Verified v1.0.4 repository public key:", public, flush=True)
    if args.check:
        return
    if args.key_path is None:
        p.error("specify the release key file or directory")
    if not args.resume:
        release.require(
            api("")["permissions"].get("admin"),
            "GitHub repository administration access is required",
        )
    secret, encrypted = signing_material(args.key_path, public)
    passphrase = None
    if encrypted:
        release.require(
            sys.stdin.isatty(),
            "configure a protected key from an interactive administrator terminal",
        )
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            try:
                passphrase = getpass.getpass(
                    "PKCS#8 passphrase for the GitHub signing environment: "
                ).encode()
            except getpass.GetPassWarning:
                raise ValueError(
                    "the administrator terminal must support hidden password input"
                ) from None
        release.require(passphrase, "the protected PKCS#8 requires a passphrase")
    if args.resume:
        resume_signing(args.resume, secret, passphrase, public)
    else:
        configure(secret, passphrase)
        print("Community signing credentials saved to the GitHub environment.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from None
