"""Build local install archives. Store signing and publishing remain separate administrator actions."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED
import tarfile

ROOT = Path(__file__).resolve().parents[1]


def package(output):
    output.mkdir(parents=True, exist_ok=True)
    artifacts = []
    version = json.loads((ROOT / "package.json").read_text())["version"]
    with tempfile.TemporaryDirectory() as tmp:
        scratch = Path(tmp)
        subprocess.run(["node", ROOT / "browser/build.mjs", scratch], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
        for family in ["chromium", "firefox"]:
            src = scratch / family
            archive = output / f"kaponir-connect-{family}-{version}.zip"
            with ZipFile(archive, "w") as data:
                for path in sorted(src.rglob("*")):
                    if path.is_file():
                        info = ZipInfo(path.relative_to(src).as_posix(), (1980, 1, 1, 0, 0, 0))
                        info.external_attr = 0o100644 << 16
                        info.create_system = 3
                        data.writestr(info, path.read_bytes(), compress_type=ZIP_DEFLATED, compresslevel=9)
            with ZipFile(archive) as data:
                assert data.testzip() is None and json.loads(data.read("manifest.json"))["version"] == version
            artifacts.append(archive)
        results = subprocess.check_output(["npm", "pack", "--ignore-scripts", "--json", "--pack-destination", scratch],
                                          cwd=ROOT, text=True)
        archive = scratch / json.loads(results)[0]["filename"]
        with tarfile.open(archive, "r:gz") as data:
            names = data.getnames()
            assert all(name.startswith("package/") and not name.startswith(("package/test/", "package/dist/"))
                       for name in names)
            assert "package/bin/kpn.mjs" in names and "package/clients/claude/register.js" in names
        dest = output / archive.name
        dest.write_bytes(archive.read_bytes())
        artifacts.append(dest)
    manifest = "".join(f"{sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in artifacts)
    (output / "SHA256SUMS").write_text(manifest, encoding="utf-8")
    print(manifest, end="")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    package(parser.parse_args().output.resolve())
