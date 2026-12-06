import base64
import copy
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


def load(name):
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).with_name(name + ".py")
    )
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


release = load("community-release")
setup = load("configure-community-release")


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.sha = "1" * 40
        self.marker = "<!-- kaponir-community " + self.sha + " -->"
        for name in release.ASSETS:
            (self.dir / name).write_bytes(name.encode())
        self.draft = dict(
            id=123, tag_name="v1.2.3", body=self.marker, draft=True, assets=[]
        )
        self.uploads = []

    def cli(self, *args):
        if args[:2] == ("release", "upload"):
            name = args[3].name
            self.uploads.append(name)
            self.draft["assets"] = [
                a for a in self.draft["assets"] if a["name"] != name
            ]
            self.draft["assets"].append(
                {
                    "name": name,
                    "size": (self.dir / name).stat().st_size,
                    "digest": release.digest(self.dir / name),
                }
            )
        elif "PATCH" in args:
            assert len(self.draft["assets"]) == len(release.ASSETS)
            self.draft["draft"] = False
        else:
            raise AssertionError(args)

    def publish(self):
        with (
            patch.object(release, "gh", side_effect=self.cli),
            patch.object(
                release, "release", side_effect=lambda _: copy.deepcopy(self.draft)
            ),
        ):
            release.publish(self.dir, "v1.2.3", self.sha, 1, "fixture")

    def test_resumes_owned_draft_and_only_publishes_after_full_readback(self):
        self.cli("release", "upload", "v1.2.3", self.dir / release.MANIFEST)
        self.uploads.clear()
        self.publish()
        self.assertFalse(self.draft["draft"])
        self.assertEqual(set(self.uploads), set(release.ASSETS) - {release.MANIFEST})
        with patch.object(release, "verify_public") as verify:
            self.publish()
            verify.assert_called_once_with("v1.2.3", "fixture", self.sha, 1)

    def test_foreign_draft_and_mismatched_upload_are_never_published(self):
        self.draft["body"] = "some other release"
        with self.assertRaises(ValueError):
            self.publish()
        self.assertFalse(self.uploads)
        self.draft["body"] = self.marker
        with (
            patch.object(
                release, "release", side_effect=lambda _: copy.deepcopy(self.draft)
            ),
            patch.object(release, "gh", return_value=b""),
        ):
            with self.assertRaisesRegex(ValueError, "uploaded assets"):
                release.publish(self.dir, "v1.2.3", self.sha, 1, "fixture")
        self.assertTrue(self.draft["draft"])

    def test_draft_discovery_after_rest_tag_404(self):
        missing = subprocess.CompletedProcess([], 1, stderr=b"HTTP 404")
        with (
            patch.object(subprocess, "run", return_value=missing),
            patch.object(
                release, "gh", return_value=json.dumps([[self.draft]]).encode()
            ),
        ):
            self.assertEqual(release.release("v1.2.3"), self.draft)

    def test_prerelease_cannot_complete_a_stable_publication(self):
        existing = dict(self.draft, draft=False, prerelease=True)
        result = subprocess.CompletedProcess(
            [], 0, stdout=json.dumps(existing).encode()
        )
        with patch.object(subprocess, "run", return_value=result):
            with self.assertRaisesRegex(ValueError, "prerelease"):
                release.release("v1.2.3")

    def test_raw_signature_legacy_compatibility_and_key_provisioning(self):
        pem = self.dir / "key.pem"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ED25519", "-out", pem], check=True
        )
        pub = release.openssl("pkey", "-in", pem, "-pubout", "-outform", "DER")[
            -32:
        ].hex()
        with self.assertRaisesRegex(ValueError, "no matching"):
            setup.signing_material(pem, release.public_key())
        archive = self.dir / "v1.0.4.json"
        archive.write_bytes(b"fixture anchor")
        (self.dir / "v1.0.4.sig").write_bytes(
            release.openssl("pkeyutl", "-sign", "-rawin", "-inkey", pem, "-in", archive)
        )
        (self.dir / "community-ed25519.hex").write_text(pub, encoding="ascii")
        with patch.object(release, "TRUST", self.dir):
            self.assertEqual(release.public_key(), pub)
        der, protected = setup.signing_material(pem, pub)
        self.assertFalse(protected)
        with patch.dict(
            os.environ,
            COMMUNITY_SIGNING_KEY=base64.b64encode(der).decode(),
            COMMUNITY_SIGNING_PASSPHRASE="",
        ):
            release.sign(self.dir, pub)
        sig = self.dir / release.SIGNATURE
        self.assertEqual(sig.stat().st_size, 64)
        (self.dir / release.MANIFEST).write_bytes(b"different manifest bytes")
        with self.assertRaises(subprocess.CalledProcessError):
            release.verify_signature(pub, self.dir / release.MANIFEST, sig)

    def test_protected_pkcs8_is_transferred_intact_and_only_unlocked_by_the_signer(
        self,
    ):
        pem = self.dir / "fixture.pem"
        release.openssl("genpkey", "-algorithm", "ED25519", "-out", pem)
        pub = release.openssl("pkey", "-in", pem, "-pubout", "-outform", "DER")[
            -32:
        ].hex()
        passphrase = "fixture with spaces and $quotes"
        protected = release.openssl(
            "pkcs8",
            "-topk8",
            "-v2",
            "aes-256-cbc",
            "-in",
            pem,
            "-outform",
            "DER",
            "-passout",
            "stdin",
            stdin=passphrase.encode() + b"\n",
        )
        pem.unlink()
        (self.dir / "public.hex").write_text(pub + "\n", encoding="ascii")
        for filename, contents in [
            ("protected.der", protected),
            (
                "protected.pem",
                b"-----BEGIN ENCRYPTED PRIVATE KEY-----\n"
                + base64.encodebytes(protected)
                + b"-----END ENCRYPTED PRIVATE KEY-----\n",
            ),
        ]:
            (self.dir / filename).write_bytes(contents)
        with patch.object(
            setup.release, "openssl", wraps=setup.release.openssl
        ) as local_openssl:
            der, locked = setup.signing_material(self.dir, pub)
            self.assertTrue(locked)
            self.assertEqual(der, protected)
            self.assertTrue(
                all(
                    call.args[0] == "asn1parse" for call in local_openssl.call_args_list
                )
            )
        payload = {
            "COMMUNITY_SIGNING_KEY": base64.b64encode(der).decode(),
            "COMMUNITY_SIGNING_PASSPHRASE": passphrase,
        }
        with patch.dict(os.environ, payload):
            release.sign(self.dir, pub)
        release.verify_signature(
            pub, self.dir / release.MANIFEST, self.dir / release.SIGNATURE
        )
        with patch.dict(
            os.environ, payload | {"COMMUNITY_SIGNING_PASSPHRASE": "wrong"}
        ):
            with self.assertRaisesRegex(ValueError, "credentials"):
                release.sign(self.dir, pub)
        with patch.dict(os.environ, payload):
            with self.assertRaisesRegex(ValueError, "differ"):
                release.sign(self.dir, release.public_key())

    def test_resume_checks_credentials_before_writing_secrets_and_reuses_the_tag(self):
        pem = self.dir / "local.pem"
        release.openssl("genpkey", "-algorithm", "ED25519", "-out", pem)
        pub = release.openssl("pkey", "-in", pem, "-pubout", "-outform", "DER")[
            -32:
        ].hex()
        password = b"just a fixture passphrase"
        der = release.openssl(
            "pkcs8",
            "-topk8",
            "-in",
            pem,
            "-outform",
            "DER",
            "-v2",
            "aes-256-cbc",
            "-passout",
            "stdin",
            stdin=password + b"\n",
        )
        run = {
            "id": 345,
            "head_sha": self.sha,
            "head_branch": "v1.2.3",
            "status": "completed",
            "conclusion": "failure",
        }
        job = {"name": "sign", "conclusion": "failure"}
        artifact = {"name": "community-unsigned", "expired": False}
        writes = []

        def api(route, method="GET"):
            if method == "POST":
                writes.append(route)
                return None
            return {
                "/commits/v1.2.3": {"sha": self.sha},
                "/actions/workflows/community-release.yml/runs?event=push&branch=v1.2.3&per_page=1": {
                    "workflow_runs": [run]
                },
                "/actions/runs/345/jobs?filter=latest&per_page=100": {"jobs": [job]},
                "/actions/runs/345/artifacts?per_page=100": {"artifacts": [artifact]},
            }[route]

        with (
            patch.object(setup, "api", side_effect=api),
            patch.object(setup, "set_signing_credentials") as store,
        ):
            with self.assertRaisesRegex(ValueError, "credentials"):
                setup.resume_signing("v1.2.3", der, b"incorrect", pub)
            with self.assertRaisesRegex(ValueError, "differ"):
                setup.resume_signing("v1.2.3", der, password, release.public_key())
            store.assert_not_called()
            self.assertEqual(writes, [])
            setup.resume_signing("v1.2.3", der, password, pub)
            store.assert_called_once_with(der, password)
            self.assertEqual(writes, ["/actions/runs/345/rerun-failed-jobs"])
            artifact["expired"] = True
            setup.resume_signing("v1.2.3", der, password, pub)
            self.assertEqual(writes[-1], "/actions/runs/345/rerun")
            store.reset_mock()
            run["status"] = "in_progress"
            with self.assertRaisesRegex(ValueError, "failed Community release run"):
                setup.resume_signing("v1.2.3", der, password, pub)
            store.assert_not_called()
