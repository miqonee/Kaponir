import shutil
import tempfile
import unittest
from pathlib import Path

from new_detector import CATALOG, create


class DetectorTemplate(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        for name in ("community-build", "template"):
            shutil.copytree(CATALOG / name, self.root / name)
        self.registry = self.root / "community/mod.rs"
        self.registry.parent.mkdir()
        self.registry.write_bytes(b"//! Test modules\n")

    def test_creates_rust_by_default_and_preserves_existing_work(self):
        previous = self.registry.read_bytes()
        new = create("community-seal", self.root)
        self.assertEqual(new.parent, self.root / "community")
        self.assertEqual({p.name for p in new.iterdir()}, {"detector.rs", "tests.rs", "README.md"})
        for path in new.iterdir():
            self.assertIn(new.name, path.read_text(encoding="utf-8"))
        (new / "detector.rs").write_bytes(b"existing")
        for toml in (False, True):
            with self.assertRaises(FileExistsError):
                create(new.name, self.root, toml=toml)
        self.assertEqual((new / "detector.rs").read_bytes(), b"existing")
        declaration = b'#[path = "community-seal/detector.rs"]\nmod community_seal;\n'
        self.assertEqual(self.registry.read_bytes(), previous + declaration)

    def test_registers_path_and_module_together_in_rustfmt_order(self):
        header = self.registry.read_text(encoding="utf-8")
        for slug in ("warehouse", "apple", "app-store", "app2"):
            create("community-" + slug, self.root)
        self.assertEqual(
            self.registry.read_text(encoding="utf-8"),
            header
            + '#[path = "community-app2/detector.rs"]\nmod community_app2;\n'
            + '#[path = "community-app-store/detector.rs"]\nmod community_app_store;\n'
            + '#[path = "community-apple/detector.rs"]\nmod community_apple;\n'
            + '#[path = "community-warehouse/detector.rs"]\nmod community_warehouse;\n',
        )

    def test_rejects_bad_paths_and_name_collisions(self):
        for name in ["community-../x", "community-1", "lang-ru", "community-", "community-" + "a" * 49]:
            with self.assertRaises(ValueError):
                create(name, self.root)
        with self.assertRaises(FileExistsError):
            create("community-build", self.root)

    def test_incomplete_template_does_not_register_a_broken_module(self):
        previous = self.registry.read_bytes()
        (self.root / "template/tests.rs").unlink()
        with self.assertRaises(FileNotFoundError):
            create("community-seal", self.root)
        self.assertFalse((self.root / "community/community-seal").exists())
        self.assertEqual(previous, self.registry.read_bytes())

    def test_does_not_follow_registry_symlinks(self):
        self.registry.unlink()
        self.registry.symlink_to(self.root / "not-a-registry")
        with self.assertRaises(ValueError):
            create("community-seal", self.root)
        self.assertFalse(self.registry.resolve().exists())

    def test_creates_isolated_pack_and_never_overwrites(self):
        previous = self.registry.read_bytes()
        new = create("community-seal", self.root, toml=True)
        self.assertIn('id = "community-seal"', (new / "detector.toml").read_text(encoding="utf-8"))
        self.assertEqual((new / "tests/corpus.jsonl").read_bytes(),
                         (self.root / "community-build/tests/corpus.jsonl").read_bytes())
        (new / "detector.toml").write_bytes(b"existing")
        with self.assertRaises(FileExistsError):
            create(new.name, self.root, toml=True)
        self.assertEqual((new / "detector.toml").read_bytes(), b"existing")
        self.assertEqual(self.registry.read_bytes(), previous)


class CommunityRegistry(unittest.TestCase):
    def test_every_contribution_has_a_test_module(self):
        root = CATALOG / "community"
        registry = (root / "mod.rs").read_text(encoding="utf-8")
        for path in root.iterdir():
            if path.name == "mod.rs":
                continue
            self.assertTrue(path.is_dir() and not path.is_symlink(), path)
            self.assertRegex(path.name, r"^community-[a-z][a-z0-9-]{0,47}$")
            self.assertFalse((CATALOG / path.name).exists())
            for name in ("detector.rs", "tests.rs", "README.md"):
                self.assertTrue((path / name).is_file() and not (path / name).is_symlink(), path)
            module = path.name.replace("-", "_")
            self.assertIn(f'#[path = "{path.name}/detector.rs"]\nmod {module};', registry)
