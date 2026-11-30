#!/usr/bin/env python3
"""Measure a fresh local Kaponir binary on the repository's synthetic corpus."""
import argparse
from collections import Counter, defaultdict
import json
import math
import os
from pathlib import Path
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

from check_learning_corpus import ROOT, load_corpus, occurrences


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request(opener, url, body=None):
    req = urllib.request.Request(url, data=None if body is None else json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    with opener.open(req, timeout=20) as response:
        return json.load(response)


def score(original, private, public, result):
    # Keep UTF-8 byte coordinates throughout. Only actual replacements count.
    encoded = original.encode()
    replacements = []
    for r in result["replacements"]:
        a, b = r["start"], r["end"]
        # Inflection records may carry a dictionary lemma in 'original', while
        # their interval is still the exact prefix replaced on the wire.
        if not 0 <= a < b <= len(encoded):
            raise ValueError("replacement outside input")
        encoded[a:b].decode("utf-8")
        replacements.append((a, b))
    replacements.sort()

    def bounds(value):
        return ((len(original[:m.start()].encode()), len(original[:m.end()].encode()))
                for m in occurrences(original, value))

    def overlaps(start, end):
        return any(a < end and start < b for a, b in replacements)

    def covered(start, end):
        for a, b in replacements:
            if a > start:
                return False
            if b > start:
                start = b
                if start >= end:
                    return True
        return False

    by_kind = defaultdict(Counter)
    for value, kind in private.items():
        for a, b in bounds(value):
            state = "full" if covered(a, b) else "partial" if overlaps(a, b) else "none"
            by_kind[kind][state] += 1
    controls = Counter()
    for value in public:
        for a, b in bounds(value):
            controls["touched" if overlaps(a, b) else "untouched"] += 1
    return by_kind, controls


def run(binary, repeats):
    _, private, public, docs, _ = load_corpus(ROOT)
    endpoint = f"http://127.0.0.1:{port()}"
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with tempfile.TemporaryDirectory(prefix="kaponir-synthetic-") as home:
        env = {key: value for key, value in os.environ.items() if not key.startswith("KAPONIR_")}
        subprocess.run([str(binary), "--home", home, "init"], env=env,
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        process = subprocess.Popen([str(binary), "--home", home, "serve", "--listen", endpoint[7:]],
                                   env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 20
            while True:
                try:
                    request(opener, endpoint + "/api/v1/ui/info")
                    break
                except urllib.error.URLError:
                    if process.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError("local Kaponir fixture did not start") from None
                    time.sleep(.1)
            kinds = defaultdict(Counter)
            public_totals = Counter()
            samples = []
            for name, original in docs.items():
                body = {"text": original, "format": "auto", "commit": False}
                path = endpoint + "/api/v1/ui/mask"
                result = request(opener, path, body)  # warm-up and correctness sample
                assert result["committed"] is False
                per_kind, controls = score(original, {v: k for (doc, v), (k, _) in private.items()
                                                     if doc == name}, public[name], result)
                public_totals.update(controls)
                for kind, values in per_kind.items():
                    kinds[kind].update(values)
                for _ in range(repeats):
                    start = time.perf_counter()
                    request(opener, path, body)
                    samples.append((time.perf_counter() - start) * 1000)
            samples.sort()
            totals = Counter()
            for values in kinds.values():
                totals.update(values)
            return {
                "synthetic_documents": len(docs),
                "private_occurrences": dict(totals),
                "public_control_occurrences": dict(public_totals),
                "by_kind": {kind: dict(values) for kind, values in sorted(kinds.items())},
                "local_preview_ms": {"samples": len(samples),
                                     "p50": round(statistics.median(samples), 3),
                                     "p95": round(samples[math.ceil(len(samples) * .95) - 1], 3)},
                "fully_covered_is_conservative": "Any uncovered byte counts as partial; does not imply the complete original remains visible.",
            }
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if not 1 <= args.repeats <= 100:
        parser.error("--repeats must be from 1 to 100")
    print(json.dumps(run(args.binary.resolve(), args.repeats), indent=2))


if __name__ == "__main__":
    main()
