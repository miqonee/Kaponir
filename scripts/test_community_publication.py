import copy
import importlib.util
import json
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
            release.publish(self.dir, "v1.2.3", self.sha, 1)

    def test_resumes_owned_draft_and_only_publishes_after_full_readback(self):
        self.cli("release", "upload", "v1.2.3", self.dir / release.MANIFEST)
        self.uploads.clear()
        self.publish()
        self.assertFalse(self.draft["draft"])
        self.assertEqual(set(self.uploads), set(release.ASSETS) - {release.MANIFEST})
        with patch.object(release, "verify_public") as verify:
            self.publish()
            verify.assert_called_once_with("v1.2.3", self.sha, 1)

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
                release.publish(self.dir, "v1.2.3", self.sha, 1)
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

    def test_publication_policy_has_no_private_credentials(self):
        workflow = (
            release.ROOT / ".github/workflows/community-release.yml"
        ).read_text()
        self.assertIn("uses: actions/attest@", workflow)
        self.assertIn("id-token: write", workflow)
        self.assertNotIn("secrets.COMMUNITY_SIGNING", workflow)
        self.assertIn("kaponir-update.json.sigstore.json", release.ASSETS)
