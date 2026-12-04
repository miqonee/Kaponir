#!/usr/bin/env python3
"""Verify the version a Community binary actually reports, without providers."""

import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import tempfile
import time
import tomllib


ROOT = Path(__file__).resolve().parents[1]
VERSION = r"(?:0|[1-9][0-9]*)"
TAG = re.compile(rf"v{VERSION}\.{VERSION}\.{VERSION}")


def expected_version(tag):
    if tag is None:
        with (ROOT / "Cargo.toml").open("rb") as f:
            return tomllib.load(f)["workspace"]["package"]["version"]
    if not TAG.fullmatch(tag):
        raise ValueError("the distribution must use a stable vX.Y.Z tag")
    return tag[1:]


def read_about(port, token):
    # An IP literal and http.client with no redirects or environment proxy.
    with closing(HTTPConnection("127.0.0.1", port, timeout=2)) as conn:
        conn.request("GET", "/api/v1/ui/info", headers={"Authorization": "Bearer " + token})
        with conn.getresponse() as response:
            if response.status != 200:
                raise RuntimeError(f"About returned HTTP {response.status}")
            data = response.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024:
                raise RuntimeError("About response exceeded the test limit")
            return json.loads(data)["version"]


def check(binary, expected):
    if not binary.is_file():
        raise ValueError("expected a local binary")
    with tempfile.TemporaryDirectory(prefix="kaponir-version-check-") as directory:
        scratch = Path(directory)
        home = scratch / "application"
        token = secrets.token_urlsafe(24)
        env = {
            "PATH": os.defpath,
            "HOME": str(scratch),
            "KAPONIR_API_TOKEN": token,
        }
        command = [binary, "--home", home]
        cli = subprocess.check_output(
            [*command, "--version"], env=env, text=True, timeout=15,
        ).strip()
        if cli != f"kaponir {expected}":
            raise RuntimeError(f"CLI build version does not match expected {expected}")
        subprocess.run(
            [*command, "init", "--without-dataset"], env=env, check=True,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30,
        )
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        server = subprocess.Popen(
            [*command, "serve", "--listen", f"127.0.0.1:{port}"], env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 15
            while server.poll() is None and time.monotonic() < deadline:
                try:
                    about = read_about(port, token)
                    break
                except OSError:
                    time.sleep(0.05)
            else:
                raise RuntimeError("the disposable Community server did not start")
            if about != expected:
                raise RuntimeError(f"About build version does not match expected {expected}")
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()
    print(f"PASS Community CLI and About version: {expected}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda p: Path(p).resolve())
    parser.add_argument("--tag", help="official tag; without it expect the workspace development version")
    args = parser.parse_args()
    try:
        check(args.binary, expected_version(args.tag))
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Community release identity check: {error}\n")
