"""Pin a reviewed Connect release for offline Community builds.

Use the SHA-256 of SHA256SUMS from the reviewed release record. Never derive
the expected digest from the download directory itself.
"""
import argparse
import hashlib
from pathlib import Path
import re

DESTINATION = Path(__file__).resolve().parents[1] / 'crates/kaponir-proxy/connect-release'


def stage(source, version, digest, destination=DESTINATION):
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version):
        raise ValueError('Expected a numeric Connect version')
    sums = (source / 'SHA256SUMS').read_bytes()
    if hashlib.sha256(sums).hexdigest() != digest:
        raise ValueError('Unexpected SHA256SUMS digest')
    archives = {
        'chromium.zip': f'kaponir-connect-chromium-{version}.zip',
        'firefox.zip': f'kaponir-connect-firefox-{version}.zip',
        'cli.tgz': f'kaponir-connect-{version}.tgz',
    }
    # Read known names only. Check the entire set before changing any file.
    releases = {key: (source / name).read_bytes() for key, name in archives.items()}
    manifest = ''.join(f'{hashlib.sha256(releases[key]).hexdigest()}  {name}\n'
                       for key, name in archives.items())
    if manifest.encode() != sums:
        raise ValueError('Archive names, order or digests differ from the approved release')
    destination.mkdir(parents=True, exist_ok=True)
    for name, data in releases.items():
        (destination / name).write_bytes(data)
    (destination / 'SHA256SUMS').write_bytes(sums)
    (destination / 'pin').write_bytes(f'{version} {digest}\n'.encode())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path, help='directory containing the three archives and SHA256SUMS')
    parser.add_argument('version', help='Connect release version, e.g. 0.5.0')
    parser.add_argument('digest', help='reviewed SHA-256 digest of SHA256SUMS')
    opts = parser.parse_args()
    stage(opts.source, opts.version, opts.digest)
