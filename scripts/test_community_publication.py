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
            id=123,
            tag_name="v1.2.3",
            target_commitish=self.sha,
            body=self.marker,
            draft=True,
            prerelease=False,
            assets=[],
        )
        self.uploads = []
        self.route = f"repos/{release.REPO}/releases"

    def cli(self, *args):
        if args == ("api", self.route + "/123"):
            return json.dumps(self.draft).encode()
        if args[:3] == ("api", "--method", "POST"):
            file = args[-1]
            name = file.name
            self.assertEqual(
                args[3],
                f"https://uploads.github.com/{self.route}/123/assets?name={name}",
            )
            self.assertIn(f"Content-Length: {file.stat().st_size}", args)
            self.assertNotIn(name, [a["name"] for a in self.draft["assets"]])
            self.uploads.append(name)
            self.draft["assets"].append(
                {
                    "name": name,
                    "id": len(self.uploads),
                    "state": "uploaded",
                    "size": file.stat().st_size,
                    "digest": release.digest(file),
                }
            )
        elif args[:3] == ("api", "--method", "DELETE"):
            self.draft["assets"].remove(
                next(
                    a
                    for a in self.draft["assets"]
                    if args[3] == f"{self.route}/assets/{a['id']}"
                )
            )
        elif "PATCH" in args:
            self.assertEqual(args[3], self.route + "/123")
            self.assertEqual(len(self.draft["assets"]), len(release.ASSETS))
            self.draft["draft"] = False
        elif args[:2] == ("api", self.route + "/generate-notes"):
            return b'{"body":"notes"}'
        elif args[:2] == ("api", self.route):
            return json.dumps(self.draft).encode()
        else:
            raise AssertionError(args)

    def publish(self, lookup=None, cli=None):
        with (
            patch.object(release, "gh", side_effect=cli or self.cli),
            patch.object(
                release, "release", side_effect=lookup or [copy.deepcopy(self.draft)]
            ) as discover,
        ):
            release.publish(self.dir, "v1.2.3", self.sha, 1)
            discover.assert_called_once_with("v1.2.3")

    def test_new_draft_uses_creation_id_even_when_tag_lookup_is_stale(self):
        self.publish(lookup=[None])
        self.assertEqual(self.uploads, list(release.ASSETS))
        self.assertFalse(self.draft["draft"])

    def test_resumes_owned_draft_and_only_publishes_after_full_readback(self):
        self.draft["assets"] = [
            dict(
                id=10,
                name=release.MANIFEST,
                state="uploaded",
                size=(self.dir / release.MANIFEST).stat().st_size,
                digest=release.digest(self.dir / release.MANIFEST),
            ),
            dict(id=11, name=release.SIGNATURE, state="starter", size=0, digest=None),
        ]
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

        def corrupt_upload(*args):
            result = self.cli(*args)
            if args[:3] == ("api", "--method", "POST"):
                self.draft["assets"][-1]["digest"] = "wrong"
            return result

        with self.assertRaisesRegex(ValueError, "uploaded assets"):
            self.publish(cli=corrupt_upload)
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
