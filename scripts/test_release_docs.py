from pathlib import Path
import tempfile
import unittest

from check_docs import check, targets
from release_check import copy_community_docs, qualify_source_links


class ReleaseDocumentationTests(unittest.TestCase):
    def test_local_docs_stay_local_and_omitted_sources_are_bound_to_the_release_revision(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'source';package = Path(temporary) / 'package'
            (root / 'docs').mkdir(parents=True);(root / 'scripts').mkdir()
            (root / 'scripts/tool.py').write_text('# synthetic source\n')
            (root / 'docs/other.md').write_text('# Kept heading\n')
            original = ('# Guide\n\n`../scripts/tool.py` [source]( <../scripts/tool.py> "code")\n'
                        '[local](other.md#kept-heading) [web](https://example.org/)\n'
                        '```md\n[example](../scripts/tool.py)\n```\n')
            (root / 'docs/guide.md').write_text(original)
            copy_community_docs(root, package)
            self.assertFalse(check(root))
            self.assertEqual(len(check(package)), 1)
            revision = 'a' * 40
            self.assertEqual(qualify_source_links(root, package, revision), 1)
            text = (package / 'docs/guide.md').read_text()
            self.assertIn('`../scripts/tool.py` [source]( <https://github.com/miqonee/Kaponir/blob/'
                          + revision + '/scripts/tool.py> "code")', text)
            self.assertIn('[local](other.md#kept-heading)', text)
            self.assertIn('```md\n[example](../scripts/tool.py)', text)
            self.assertEqual((root / 'docs/guide.md').read_text(), original)
            self.assertFalse(check(package))

    def test_community_includes_images_and_links_to_archives_at_release_revision(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'source'
            package = Path(temporary) / 'package'
            docs = root / 'docs'
            for folder in ('enterprise', 'experiments', 'images'):
                (docs / folder).mkdir(parents=True)
            (docs / 'images/start.png').write_bytes(b'fixture')
            (docs / 'enterprise/README.md').write_text('# Plan\n')
            (docs / 'experiments/chart.svg').write_text('<svg/>')
            (docs / 'README.md').write_text(
                '![Setup](images/start.png)\n[Plan](enterprise/README.md#plan)\n'
                '![Results](experiments/chart.svg)\n')
            copy_community_docs(root, package)
            self.assertEqual({p.name for p in (package / 'docs').iterdir()}, {'README.md', 'images'})
            revision = 'c' * 40
            self.assertEqual(qualify_source_links(root, package, revision), 2)
            text = (package / 'docs/README.md').read_text()
            self.assertIn('![Setup](images/start.png)', text)
            self.assertIn(revision + '/docs/enterprise/README.md#plan', text)
            self.assertIn(revision + '/docs/experiments/chart.svg', text)
            self.assertFalse(check(package))
            (package / 'docs/images/start.png').unlink()
            self.assertEqual(len(check(package)), 1)

    def test_missing_original_files_remain_errors_and_href_spans_do_not_rewrite_plain_text(self):
        line = '`one (file).py` [target]( <one (file).py> "title")\n'
        raw, start, end = next(targets(line, with_spans=True))
        self.assertEqual(raw, 'one (file).py')
        self.assertEqual(line[start:end], raw)
        self.assertGreater(start, line.index('[target]'))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / 'source';package = Path(temporary) / 'package'
            root.mkdir();package.mkdir()
            text = '# Guide\n[missing](missing.md)\n'
            (root / 'guide.md').write_text(text);(package / 'guide.md').write_text(text)
            self.assertEqual(qualify_source_links(root, package, 'b' * 40), 0)
            self.assertTrue(check(package))


if __name__ == '__main__':
    unittest.main()
