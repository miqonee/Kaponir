"""Create a data-only Kaponir detector from a tested synthetic example."""
import argparse
import re
from pathlib import Path

CATALOG = Path(__file__).resolve().parents[1] / "detectors"


def create(name, root=CATALOG):
    if not re.fullmatch(r"community-[a-z][a-z0-9-]{0,47}", name):
        raise ValueError("Expected community- followed by a lower-case slug of 1 to 48 characters")
    source = root / "community-build"
    target = root / name
    manifest = (source / "detector.toml").read_text(encoding="utf-8")
    manifest = manifest.replace('id = "community-build"', f'id = "{name}"', 1)
    cases = (source / "tests/corpus.jsonl").read_bytes()
    target.mkdir()
    (target / "tests").mkdir()
    (target / "detector.toml").write_text(manifest, encoding="utf-8")
    (target / "tests/corpus.jsonl").write_bytes(cases)
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", help="e.g. community-my-project")
    args = parser.parse_args()
    try:
        path = create(args.name)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    print(f"Edit {path / 'detector.toml'} and tests/corpus.jsonl")
    print(f'kaponir pack test "{path}"')


if __name__ == "__main__":
    main()
