import shutil
import tempfile
import unittest
from pathlib import Path
from new_detector import CATALOG, create


class DetectorTemplate(unittest.TestCase):
    def test_creates_isolated_pack_and_never_overwrites(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            template = root / "community-build"
            shutil.copytree(CATALOG / template.name, template)
            for name in ["community-../x", "community-1", "lang-ru", "community-", "community-" + "a"*49]:
                with self.assertRaises(ValueError):
                    create(name, root)
            new = create("community-seal", root)
            self.assertIn('id = "community-seal"', (new / "detector.toml").read_text(encoding="utf-8"))
            self.assertEqual((new / "tests/corpus.jsonl").read_bytes(), (template / "tests/corpus.jsonl").read_bytes())
            (new / "detector.toml").write_bytes(b"existing")
            with self.assertRaises(FileExistsError):
                create(new.name, root)
            self.assertEqual((new / "detector.toml").read_bytes(), b"existing")
