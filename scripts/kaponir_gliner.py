"""Optional local GLiNER helper. The normal worker needs only the standard library."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
import subprocess
import sys
import threading
import time
import shutil
import urllib.request
from pathlib import Path

GUARD_REVISION = "763f8aa9a7714dd2c3264f3751acdd5d854c5ac4"
GUARD_SHA = "9dfa23343254da5da32f01657d7b9a1209e76235097f4aebefcbcd94c9d6e634"

# Pin all artifacts, including the tokenizer that determines occurrence boundaries.
GUARD_FILES = {
    "config.json": (
        252,
        "8732e445974587d871b81760f30b225506d449bceaaf8185f6d226609c0157fe",
    ),
    "encoder_config/config.json": (
        895,
        "86d4ae2764f68260d3c60cb39d8722c541dccb1232afeb62e4b6abce812bfb97",
    ),
    "tokenizer.json": (
        16020604,
        "f6df10ec83bea993035b2dd7c39345a3d4fcf23421c2adb6cb4ffc1e6d1bc4b5",
    ),
    "tokenizer_config.json": (
        683,
        "cf297d3554fb563cbb43741bc61ec152c1e307a91bf1a1a8bd29ca91e6d61064",
    ),
    "model.safetensors": (1228421964, GUARD_SHA),
}


def fetch_guard_file(root, name, size, digest):
    dest = root / name
    dest.parent.mkdir(parents=True, exist_ok=True)

    def verified(path):
        if not path.is_file() or path.stat().st_size != size:
            return False
        with path.open("rb") as data:
            return hashlib.file_digest(data, "sha256").hexdigest() == digest

    if verified(dest):
        return
    url = f"https://huggingface.co/hivetrace/gliner-guard-omni/resolve/{GUARD_REVISION}/{name}"
    block = 32 * 1024 * 1024

    def fetch(start):
        end = min(size, start + block) - 1
        part = dest.with_name(dest.name + f".part-{start}")
        if part.exists() and part.stat().st_size == end - start + 1:
            return part
        for attempt in range(3):
            try:
                req = urllib.request.Request(
                    url if size <= block else url + f"?part={start}"
                )
                if size > block:
                    req.add_header("Range", f"bytes={start}-{end}")
                with (
                    urllib.request.urlopen(req, timeout=90) as reply,
                    part.open("wb") as out,
                ):
                    if (
                        size > block
                        and reply.headers.get("Content-Range")
                        != f"bytes {start}-{end}/{size}"
                    ):
                        raise ValueError("invalid_range")
                    left = end - start + 1
                    while left:
                        data = reply.read(min(left, 1024 * 1024))
                        if not data:
                            raise OSError("incomplete_download")
                        out.write(data)
                        left -= len(data)
                return part
            except (OSError, ValueError, http.client.HTTPException):
                part.unlink(missing_ok=True)
                if attempt == 2:
                    raise
                time.sleep(2**attempt)

    with ThreadPoolExecutor(max_workers=4) as pool:
        parts = list(pool.map(fetch, range(0, size, block)))
    tmp = dest.with_name(dest.name + ".tmp")
    try:
        with tmp.open("wb") as out:
            for part in parts:
                with part.open("rb") as inp:
                    shutil.copyfileobj(inp, out, 1024 * 1024)
        if not verified(tmp):
            raise ValueError("invalid_weights")
        tmp.replace(dest)
    finally:
        tmp.unlink(missing_ok=True)
        for part in parts:
            part.unlink(missing_ok=True)


# The isolated interpreter is kept warm for a burst of background jobs.
GUARD_CHILD = r"""
import contextlib, json, sys
out = sys.stdout
with contextlib.redirect_stdout(sys.stderr):
    import torch
    from gliner2 import GLiNER2
    torch.set_num_threads(2)
    torch.set_num_interop_threads(1)
    model = GLiNER2.from_pretrained(sys.argv[1]).to('cpu').eval()
    for line in sys.stdin.buffer:
        try:
            text = json.loads(line)
            candidates = {}
            byte_offset = 0
            for start in range(0, len(text), 384):
                window = text[start:start+448]
                with torch.inference_mode():
                    found = model.extract_entities(window, ['internal_hostname','user_login'],
                        threshold=0.9, include_spans=True, include_confidence=True)['entities']
                for label, spans in found.items():
                    for span in spans:
                        a,b = span['start'],span['end']
                        value = span['text']
                        if not (0 <= a < b <= len(window) and window[a:b] == value):
                            continue
                        lo = byte_offset + len(window[:a].encode())
                        hi = lo + len(value.encode())
                        score = float(span['confidence'])
                        if score >= 0.9 and score > candidates.get((lo,hi),{}).get('score',0):
                            candidates[lo,hi] = dict(start=lo,end=hi,value=value,score=score,
                                kind='HOST' if label=='internal_hostname' else 'USER')
                if start+448 >= len(text) or len(candidates)>=256:
                    break
                byte_offset += len(window[:384].encode())
            result = {'spans': list(candidates.values())[:256]}
        except Exception:
            result = {'error':'helper_inference_failed'}
        print(json.dumps(result,allow_nan=False),file=out,flush=True)
"""


class GuardHelper:
    def __init__(self, directory):
        self.directory = Path(directory) / "gliner-guard" / GUARD_REVISION
        self.python = self.directory / (
            "venv/Scripts/python.exe" if os.name == "nt" else "venv/bin/python"
        )
        self.model = self.directory / "weights"
        self.marker = self.directory / "ready"
        self.lock = threading.RLock()
        self.busy = threading.Lock()
        self.installing = False
        self.error = None
        self.process = None
        self.idle = None

    def status(self):
        with self.lock:
            state = (
                "installing"
                if self.installing
                else "ready"
                if self.marker.exists()
                and self.python.is_file()
                and (self.model / "model.safetensors").is_file()
                else "failed"
                if self.error
                else "missing"
            )
            return {"state": state, "error": self.error}

    def install(self):
        with self.lock:
            if self.status()["state"] not in ("ready", "installing"):
                self.installing = True
                self.error = None
                threading.Thread(target=self._install, daemon=True).start()
            return self.status()

    def _install(self):
        stage = "environment"
        try:
            self.directory.mkdir(parents=True, exist_ok=True)
            self.marker.unlink(missing_ok=True)

            def run(args, timeout=1200):
                subprocess.run(
                    args,
                    check=True,
                    timeout=timeout,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )

            run([sys.executable, "-m", "venv", str(self.directory / "venv")])
            pip = [
                str(self.python),
                "-m",
                "pip",
                "install",
                "--disable-pip-version-check",
            ]
            stage = "dependencies"
            cpu_index = (
                []
                if sys.platform == "darwin"
                else ["--index-url", "https://download.pytorch.org/whl/cpu"]
            )
            run(pip + cpu_index + ["torch==2.8.0"])
            run(
                pip
                + ["gliner2==2.2.0", "transformers==5.5.3", "sentencepiece", "protobuf"]
            )
            stage = "weights"
            for name, (size, digest) in GUARD_FILES.items():
                fetch_guard_file(self.model, name, size, digest)
            stage = "load"
            subprocess.run(
                [str(self.python), "-I", "-c", GUARD_CHILD, str(self.model)],
                check=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                env=self._env(),
                timeout=180,
            )
            self.marker.touch()
        except (
            OSError,
            ValueError,
            http.client.HTTPException,
            subprocess.SubprocessError,
        ):
            with self.lock:
                self.error = stage
        finally:
            with self.lock:
                self.installing = False

    def _env(self):
        return dict(
            os.environ,
            HF_HUB_OFFLINE="1",
            TRANSFORMERS_OFFLINE="1",
            TOKENIZERS_PARALLELISM="false",
        )

    def _expire(self):
        with self.lock:
            if self.idle is threading.current_thread():
                self.stop()

    def stop(self):
        with self.lock:
            if self.idle:
                self.idle.cancel()
                self.idle = None
            process, self.process = self.process, None
            if process is not None:
                process.kill()
                process.wait()
                process.stdin.close()
                process.stdout.close()

    @contextmanager
    def _slot(self):
        # Parallel LLM jobs may share a worker. Drop this optional pass before
        # stale helper requests can build up behind a busy CPU.
        if not self.busy.acquire(timeout=2):
            raise ValueError("helper_busy")
        try:
            yield
        finally:
            self.busy.release()

    def extract(self, text):
        if not isinstance(text, str) or len(text.encode()) > 65536:
            raise ValueError("invalid_helper_input")
        with self._slot():
            with self.lock:
                if self.status()["state"] != "ready":
                    raise ValueError("helper_not_ready")
                if self.idle:
                    self.idle.cancel()
                if self.process is None or self.process.poll() is not None:
                    self.process = subprocess.Popen(
                        [
                            str(self.python),
                            "-I",
                            "-u",
                            "-c",
                            GUARD_CHILD,
                            str(self.model),
                        ],
                        env=self._env(),
                        stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.DEVNULL,
                    )
                process = self.process
                # Stops hung initialization or prediction, independently of the HTTP client.
                self.idle = threading.Timer(75, self._expire)
                self.idle.daemon = True
                self.idle.start()
            try:
                process.stdin.write(json.dumps(text).encode() + b"\n")
                process.stdin.flush()
                result = json.loads(process.stdout.readline())
                if "spans" not in result:
                    raise ValueError("helper_inference_failed")
                return result
            finally:
                with self.lock:
                    if self.process is process:
                        self.idle.cancel()
                        self.idle = threading.Timer(60, self._expire)
                        self.idle.daemon = True
                        self.idle.start()
