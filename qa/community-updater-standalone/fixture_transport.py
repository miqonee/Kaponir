#!/usr/bin/env python3
"""Fixture-only release catalog / loopback HTTPS adapter. No production transport hooks."""

from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import shutil
import ssl
import sys
import tempfile
import unittest

API_HOST = "api.github.com"
ASSET_HOST = "github.com"
CDN_HOST = "release-assets.githubusercontent.com"
LATEST = "/repos/miqonee/Kaponir/releases/latest"
BASE = "/miqonee/Kaponir/releases/download/"
CDN = "/github-production-release-asset-fixture/"
SEMVER = re.compile(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
NAMES = ("kaponir-update.json", "kaponir-update.json.sig", "kaponir-linux-amd64", "kaponir-linux-arm64")
MAX_BYTES = 128 * 1024 * 1024


@dataclass(frozen=True)
class Reply:
    code: int
    body: bytes | Path = b""
    kind: str = "application/octet-stream"
    location: str | None = None


class Catalog:
    def __init__(self, path: Path, latest_tag: str, cdn: bool = False):
        self.path = path.resolve(strict=True)
        if not self.path.is_dir() or not SEMVER.fullmatch(latest_tag):
            raise ValueError("the fixture must be a directory and the latest tag must be vX.Y.Z")
        self.latest_tag = latest_tag
        self.cdn = cdn

    def asset(self, tag: str, name: str):
        if not SEMVER.fullmatch(tag) or name not in NAMES:
            return None
        candidate = self.path / tag / name
        try:
            if (candidate.resolve(strict=True) != candidate or not candidate.is_file()
                    or candidate.stat().st_size > MAX_BYTES):
                return None
        except OSError:
            return None
        return candidate

    def lookup(self, host: str, path: str):
        host = host.lower().removesuffix(":443")
        if host == API_HOST and path == LATEST:
            assets = [
                {"name": name, "browser_download_url": f"https://{ASSET_HOST}{BASE}{self.latest_tag}/{name}"}
                for name in NAMES if self.asset(self.latest_tag, name)
            ]
            if not (self.path / self.latest_tag).is_dir():
                return Reply(404)
            return Reply(200, json.dumps({
                "tag_name": self.latest_tag, "draft": False, "prerelease": False,
                "body": "Offline synthetic fixture, not a public release.", "assets": assets,
            }).encode(), "application/json")
        if host == ASSET_HOST and path.startswith(BASE):
            prefix = BASE
        elif host == CDN_HOST and path.startswith(CDN):
            prefix = CDN
        else:
            return Reply(404)
        parts = path.removeprefix(prefix).split("/")
        if len(parts) != 2:
            return Reply(404)
        tag, name = parts
        asset = self.asset(tag, name)
        if asset is None:
            return Reply(404)
        if self.cdn and host == ASSET_HOST:
            return Reply(302, location=f"https://{CDN_HOST}{CDN}{tag}/{name}")
        return Reply(200, asset, "application/json" if name.endswith(".json") else "application/octet-stream")


def serve(catalog, cert, key):
    """Call only after an operator has verified a disposable isolated guest."""
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format, *_args):
            pass

        def do_GET(self):
            host = self.headers.get("Host", "").lower().removesuffix(":443")
            reply = catalog.lookup(host, self.path)
            path_parts = self.path.rsplit("/", 2)
            tag, kind = None, "unknown"
            if host == API_HOST and self.path == LATEST:
                tag, kind = catalog.latest_tag, "latest"
            elif (host, path_parts[0] + "/") in ((ASSET_HOST, BASE), (CDN_HOST, CDN)):
                if len(path_parts) == 3 and SEMVER.fullmatch(path_parts[1]) and path_parts[2] in NAMES:
                    tag, kind = path_parts[1], path_parts[2]
            # Flush before returning bytes so a client can prove intended
            # old-manifest admission ran, not merely absence of a download.
            print(json.dumps({"fixture_http": reply.code, "request_kind": kind, "tag": tag}), flush=True)
            self.send_response(reply.code)
            self.send_header("Content-Type", reply.kind)
            self.send_header("Cache-Control", "no-store")
            if reply.location:
                self.send_header("Location", reply.location)
            if isinstance(reply.body, Path):
                with reply.body.open("rb") as f:
                    self.send_header("Content-Length", str(reply.body.stat().st_size))
                    self.end_headers()
                    shutil.copyfileobj(f, self.wfile)
            else:
                self.send_header("Content-Length", str(len(reply.body)))
                self.end_headers()
                self.wfile.write(reply.body)

    # The simple adapter does not create certificates, change OS trust, or listen on a public interface.
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(cert, key)
    with ThreadingHTTPServer(("127.0.0.1", 443), Handler) as server:
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.serve_forever()


class RoutingTests(unittest.TestCase):
    def test_allowed_routes_only_and_two_distinct_versions(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for tag in ("v1.1.0", "v1.1.1"):
                (root / tag).mkdir()
                (root / tag / NAMES[0]).write_text(f"fixture for {tag}")
                (root / tag / NAMES[2]).write_bytes(tag.encode())
            catalog = Catalog(root, "v1.1.1", True)
            metadata = catalog.lookup(API_HOST, LATEST)
            self.assertEqual(metadata.code, 200)
            result = json.loads(metadata.body)
            self.assertEqual(result["tag_name"], "v1.1.1")
            self.assertEqual(len(result["assets"]), 2)
            for tag in ("v1.1.0", "v1.1.1"):
                redirect = catalog.lookup(ASSET_HOST, f"{BASE}{tag}/{NAMES[2]}")
                self.assertEqual(redirect.code, 302)
                exact = catalog.lookup(CDN_HOST, f"{CDN}{tag}/{NAMES[2]}")
                self.assertEqual(exact.body.read_bytes(), tag.encode())
                self.assertEqual(catalog.lookup(ASSET_HOST, f"{BASE}{tag}/{NAMES[1]}").code, 404)
            self.assertEqual(catalog.lookup("other.invalid", LATEST).code, 404)
            self.assertEqual(catalog.lookup(ASSET_HOST, BASE + "../fixture-key.pem").code, 404)
            (root / "v1.1.0" / NAMES[1]).symlink_to(root / "v1.1.1" / NAMES[0])
            self.assertEqual(catalog.lookup(ASSET_HOST, f"{BASE}v1.1.0/{NAMES[1]}").code, 404)


if __name__ == "__main__":
    # Executable QA goes through qa.py and its namespace gate, never through an
    # alternate product transport or a separate workflow.
    unittest.main(argv=[sys.argv[0]], verbosity=2)
