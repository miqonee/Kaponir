"""Create a tested Rust recognizer or an optional TOML rule pack."""
import argparse
import re
import shutil
from pathlib import Path

CATALOG = Path(__file__).resolve().parents[1] / "detectors"


def create(name, root=CATALOG, *, toml=False):
    if not re.fullmatch(r"community-[a-z][a-z0-9-]{0,47}", name):
        raise ValueError("Expected community- followed by a lower-case slug of 1 to 48 characters")

    community = root / "community"
    registry = community / "mod.rs"
    if community.is_symlink() or registry.is_symlink():
        raise ValueError("Expected a local community directory and module list")
    for path in (root / name, community / name):
        if path.exists() or path.is_symlink():
            raise FileExistsError(f"Detector already exists: {path}")

    if toml:
        source = root / "community-build"
        target = root / name
        files = ["detector.toml", "tests/corpus.jsonl"]
        example = "community-build"
    else:
        source = root / "template"
        target = community / name
        files = ["detector.rs", "tests.rs", "README.md"]
        example = "community-example"
        module = name.replace("-", "_")
        modules = registry.read_text(encoding="utf-8")
        if f"mod {module};" in modules:
            raise ValueError(f"Module already declared: {module}")

    target.mkdir()
    try:
        for relative in files:
            data = (source / relative).read_bytes().replace(example.encode(), name.encode())
            dest = target / relative
            dest.parent.mkdir(exist_ok=True)
            dest.write_bytes(data)
        if not toml:
            with registry.open("a", encoding="utf-8") as stream:
                stream.write(f'#[path = "{name}/detector.rs"]\nmod {module};\n')
    except OSError:
        shutil.rmtree(target)
        raise
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", help="e.g. community-my-project")
    parser.add_argument("--toml", action="store_true", help="create a bounded TOML rule pack")
    args = parser.parse_args()
    try:
        path = create(args.name, toml=args.toml)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    if args.toml:
        print(f"Edit {path / 'detector.toml'} and tests/corpus.jsonl")
        print(f'kaponir pack test "{path}"')
    else:
        print(f"Edit detector.rs, tests.rs and README.md in {path}")
        print("cargo test --locked -p kaponir-recognizers --test community")


if __name__ == "__main__":
    main()
