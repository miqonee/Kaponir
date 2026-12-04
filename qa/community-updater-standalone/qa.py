#!/usr/bin/env python3
"""QA-only hosted harness. No product hooks; refuses to do anything outside its namespaces."""

from contextlib import contextmanager, closing
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import stat
import subprocess as sp
import sys
import time

from fixture_transport import Catalog, serve
from prepare_unsigned_fixture import manifest

HOME = Path("/home/qa")
SOURCE = HOME / "source"
HERE = Path(__file__).resolve().parent
TLS = HOME / "fixture-base" / "qa-tls"
CASE_ROOT = HOME / "cases"
STAMP_A, STAMP_B, EPOCH = "91.1.0", "91.1.1", 7
ASSET = "kaponir-linux-amd64"
PH = "sha256:" + "0" * 64
WH = "sha256:" + "1" * 64
STAGE = "namespace"
OPENSSL = "/usr/bin/openssl"
ALLOWED = {
    "HOME", "USER", "LOGNAME", "PATH", "LANG", "LC_ALL", "LC_CTYPE", "CARGO_NET_OFFLINE",
    "CARGO_HOME", "RUSTUP_HOME", "CARGO_TARGET_DIR", "QA_EXPECTED_UID", "QA_HOST_NET",
    "QA_HOST_MNT", "QA_HOST_PID",
}


def require(ok):
    if not ok:
        raise RuntimeError("QA condition did not hold")


def run(argv, *, env=None, cwd=None, data=None, ok=True, timeout=40):
    done = sp.run(list(map(str, argv)), input=data, capture_output=True, env=env, cwd=cwd, timeout=timeout)
    require(not ok or done.returncode == 0)
    return done


def namespaces():
    require(Path(os.environ["HOME"]) == HOME and Path.cwd() == HOME and not (set(os.environ) - ALLOWED))
    uid = os.getuid()
    require(uid == os.geteuid() == int(os.environ["QA_EXPECTED_UID"]) == 61234)
    for name in ("net", "mnt", "pid"):
        require(os.readlink("/proc/self/ns/" + name) != os.environ["QA_HOST_" + name.upper()])
    process = {l.split(":", 1)[0]: l.split(":", 1)[1].strip()
               for l in Path("/proc/self/status").read_text().splitlines() if ":" in l}
    require(process["NoNewPrivs"] == "1" and all(int(process[k], 16) == 0
            for k in ("CapEff", "CapPrm", "CapInh", "CapAmb", "CapBnd")))
    require(not any(p.exists() or p.is_symlink() for p in (Path("/.dockerenv"), Path("/run/.containerenv"),
            Path("/var/run/docker.sock"), Path("/run/docker.sock"), Path("/home/runner"))))
    require([d["ifname"] for d in json.loads(run(["/usr/sbin/ip", "-j", "link", "show"]).stdout)] == ["lo"])
    for family in ("-4", "-6"):
        require(not run(["/usr/sbin/ip", family, "route", "show", "default"]).stdout.strip())
    tmp = Path("/tmp").stat()
    require(tmp.st_uid == 0 and stat.S_IMODE(tmp.st_mode) == 0o1777)
    require(not os.statvfs("/tmp").f_flag & getattr(os, "ST_NOEXEC", 8))
    require(os.environ["CARGO_NET_OFFLINE"] == "true")


def tls_bootstrap():
    TLS.mkdir(parents=True, mode=0o700, exist_ok=False)
    ca, ca_key, cert, key = [TLS / n for n in ("ca.crt", "ca.key", "server.crt", "server.key")]
    csr, ext = TLS / "server.csr", TLS / "server.ext"
    # Disposable TLS material. No input is sourced from platform credentials.
    run([OPENSSL, "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        "-subj", "/CN=Kaponir isolated QA CA", "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", ca_key, "-out", ca])
    run([OPENSSL, "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=github.com",
        "-keyout", key, "-out", csr])
    ext.write_text("[qa]\nbasicConstraints=critical,CA:FALSE\n"
                   "keyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n"
                   "subjectAltName=DNS:api.github.com,DNS:github.com,DNS:release-assets.githubusercontent.com\n")
    run([OPENSSL, "x509", "-req", "-in", csr, "-CA", ca, "-CAkey", ca_key, "-CAcreateserial",
         "-out", cert, "-days", "1", "-extfile", ext, "-extensions", "qa"])
    ca_key.unlink()


def build(stamp, dest):
    env = dict(os.environ, KAPONIR_RELEASE_VERSION=stamp, KAPONIR_UPDATE_COMPAT_EPOCH=str(EPOCH))
    with (HOME / f"private-build-{stamp}.log").open("xb") as logs:
        # --frozen covers both the imported lock and the offline registry; no second fetch.
        sp.run(["cargo", "build", "--frozen", "--release", "-j", "1", "-p", "kaponir-cli", "--bin", "kaponir"],
               cwd=SOURCE, env=env, stdout=logs, stderr=logs, check=True, timeout=1200)
    out = Path(os.environ["CARGO_TARGET_DIR"]) / "release" / "kaponir"
    shutil.copyfile(out, dest)
    dest.chmod(0o700)
    run(["/usr/bin/python3", "-B", SOURCE / "tests/community_release_identity_check.py", dest,
         "--tag", "v" + stamp], timeout=45)


def keypair():
    private = HOME / "qa-signing-ed25519.key"
    public = HOME / "qa-signing-public.pem"
    trusted = HOME / "trusted-qa-ed25519.hex"
    run([OPENSSL, "genpkey", "-algorithm", "ED25519", "-out", private])
    private.chmod(0o600)
    run([OPENSSL, "pkey", "-in", private, "-pubout", "-out", public])
    spki = run([OPENSSL, "pkey", "-pubin", "-in", public, "-outform", "DER"]).stdout
    prefix = bytes.fromhex("302a300506032b6570032100")
    require(spki.startswith(prefix) and len(spki) == len(prefix) + 32)
    trusted.write_text(spki[len(prefix):].hex() + "\n")
    trusted.chmod(0o600)
    return private, public, trusted


def signed_doc(path, value, private, public):
    path.write_text(json.dumps(value, sort_keys=True, indent=2) + "\n")
    sig = path.with_suffix(".json.sig")
    run([OPENSSL, "pkeyutl", "-sign", "-inkey", private, "-rawin", "-in", path, "-out", sig])
    require(sig.stat().st_size == 64)
    run([OPENSSL, "pkeyutl", "-verify", "-pubin", "-inkey", public, "-rawin", "-in", path, "-sigfile", sig])


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def populate(case, binaries, revision, private, public, change=None):
    """Separate immutable test catalog for each case; the real test executables stay untouched."""
    case.mkdir(mode=0o700)
    for stamp in (STAMP_A, STAMP_B):
        if change == "missing-old" and stamp == STAMP_A:
            continue
        d = case / ("v" + stamp)
        d.mkdir(mode=0o700)
        path = d / ASSET
        source = binaries[stamp]
        os.link(source, path)
        doc = manifest("v" + stamp, revision, EPOCH, path, [PH, WH])
        if change == "old-epoch" and stamp == STAMP_A:
            doc["data_compat"] = EPOCH + 1
        if change == "old-wrong-hash" and stamp == STAMP_A:
            field = doc["binaries"][0]
            current = field["sha256"]
            field["sha256"] = ("0" if current[0] != "0" else "1") + current[1:]
        if change in ("non-elf", "wrong-arch") and stamp == STAMP_B:
            path.unlink()  # unlink only this test catalog's link, never modify the shared ELF
            inert = bytearray(b"qa" + b"\0" * 62)
            if change == "wrong-arch":
                inert[:7] = b"\x7fELF\x02\x01\x01"
                inert[16] = 3
                inert[18] = 183
            path.write_bytes(inert)
            doc["binaries"][0]["size"] = len(inert)
            doc["binaries"][0]["sha256"] = hashlib.sha256(inert).hexdigest()
        mp = d / "kaponir-update.json"
        signed_doc(mp, doc, private, public)
        if change == "bad-old-signature" and stamp == STAMP_A:
            sig = mp.with_suffix(".json.sig")
            value = sig.read_bytes()
            sig.write_bytes(bytes([value[0] ^ 1]) + value[1:])
        if change == "bad-new-bytes" and stamp == STAMP_B:
            path.unlink()
            shutil.copyfile(source, path)
            with path.open("r+b") as f:
                f.seek(-1, os.SEEK_END)
                value = f.read(1)
                f.seek(-1, os.SEEK_END)
                f.write(bytes([value[0] ^ 1]))


def wait_ready(proc, address, timeout=15):
    until = time.monotonic() + timeout
    while time.monotonic() < until and proc.poll() is None:
        try:
            with socket.create_connection(address, timeout=0.25):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError("fixture listener did not become ready")


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=8)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=8)


@contextmanager
def releases(case):
    log = case / "request-status.jsonl"
    with log.open("xb") as stream:
        p = sp.Popen(["/usr/bin/python3", "-B", str(HERE / "qa.py"), "serve-fixture", str(case)],
                     stdout=stream, stderr=sp.DEVNULL)
        try:
            wait_ready(p, ("127.0.0.1", 443))
            yield log
        finally:
            stop(p)


@contextmanager
def instance(binary, data, token):
    env = {**os.environ, "KAPONIR_API_TOKEN": token}  # synthetic normal runtime operator token
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    command = [binary, "--home", data, "serve", "--listen", f"127.0.0.1:{port}"]
    p = sp.Popen(list(map(str, command)), env=env, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        until = time.monotonic() + 15
        while time.monotonic() < until and p.poll() is None:
            try:
                about(port, token)
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("fixture app did not become ready")
        yield port
    finally:
        stop(p)


def about(port, token):
    with closing(HTTPConnection("127.0.0.1", port, timeout=2)) as conn:
        conn.request("GET", "/api/v1/ui/info", headers={"Authorization": "Bearer " + token})
        with conn.getresponse() as r:
            require(r.status == 200)
            result = r.read(1024 * 1024 + 1)
            require(len(result) <= 1024 * 1024)
            return json.loads(result)["version"]


def install_case(case, a):
    p = case / "install"
    p.mkdir(mode=0o700)
    binary, data = p / "kaponir", case / "application"
    shutil.copyfile(a, binary)
    binary.chmod(0o700)
    run([binary, "--home", data, "init", "--without-dataset"])
    return binary, data


def product(binary, data, *args, **kwargs):
    return run([binary, "--home", data, *args], **kwargs)


def tree_hashes(path):
    return {str(p.relative_to(path)): (digest(p), p.stat().st_mode) for p in sorted(path.rglob("*")) if p.is_file()}


def scratch_paths():
    return sorted(p.name for p in Path("/tmp").glob("kaponir-update-*"))


def positive(case, a, b, trusted):
    binary, data = install_case(case, a)
    token = secrets.token_urlsafe(24)
    original = b"password: Cedar-47!Plum\n"
    masked = product(binary, data, "mask", data=original).stdout
    require(b"ANON" in masked and b"Cedar-47!Plum" not in masked)
    require(product(binary, data, "restore", data=masked).stdout == original)
    with releases(case):
        before = tree_hashes(case/"install")
        check = product(binary, data, "update", "--trust-key", trusted)
        require(("Available: " + STAMP_B).encode() in check.stdout and b"Check only" in check.stdout)
        require(tree_hashes(case/"install") == before)
        with instance(binary, data, token) as port:
            require(about(port, token) == STAMP_A)
            product(binary, data, "update", "--apply", "--trust-key", trusted, timeout=60)
            require(digest(binary) == digest(b))
            require(digest(binary.parent/".kaponir.previous") == digest(a))
            require(about(port, token) == STAMP_A)
        with instance(binary, data, token) as port:
            require(about(port, token) == STAMP_B)
        require(product(binary, data, "restore", data=masked).stdout == original)
    print("QA_CHILD_PASS check-apply-restart", flush=True)
    product(binary, data, "update", "--rollback")
    require(digest(binary) == digest(a))
    with instance(binary, data, token) as port:
        require(about(port, token) == STAMP_A)
    recovered = case/"recovered-home"
    shutil.copytree(data, recovered)
    require(product(binary, recovered, "restore", data=masked).stdout == original)
    print("QA_CHILD_PASS rollback-restore", flush=True)


def negative(case, a, trusted, fault):
    binary, data = install_case(case, a)
    initial = tree_hashes(case)
    before_tmp = scratch_paths()
    messages = {
        "no-trust": b"resolve the locally trusted public key",
        "missing-old": b"cannot verify the installed standalone release",
        "bad-old-signature": b"manifest signature verification failed",
        "old-wrong-hash": b"installed executable differs from its signed release",
        "old-epoch": b"installed binary's data epoch differs from the signed release",
        "bad-new-bytes": b"binary SHA-256 mismatch",
        "non-elf": b"Release is not a supported ELF executable for this architecture",
        "wrong-arch": b"Release is not a supported ELF executable for this architecture",
    }
    key = case/"nonexistent-key" if fault == "no-trust" else trusted
    with releases(case) as log:
        done = product(binary, data, "update", "--apply", "--trust-key", key, ok=False)
    require(done.returncode != 0 and messages[fault] in done.stderr)
    if fault == "old-wrong-hash":
        require(b"binary SHA-256 mismatch" in done.stderr)
    requests = [json.loads(l) for l in log.read_text().splitlines()]
    kinds = [r["request_kind"] for r in requests]
    def receipt(tag, kind, status):
        return {"tag":tag, "request_kind":kind, "fixture_http":status} in requests
    if fault == "no-trust":
        require(not requests)
    elif fault in ("missing-old", "bad-old-signature", "old-wrong-hash", "old-epoch"):
        require(receipt("v"+STAMP_B, "latest", 200) and ASSET not in kinds)
        require(receipt("v"+STAMP_A, "kaponir-update.json", 404 if fault=="missing-old" else 200))
        if fault != "missing-old":
            require(receipt("v"+STAMP_A, "kaponir-update.json.sig", 200))
    else:
        require(receipt("v"+STAMP_B, ASSET, 200))
    later = tree_hashes(case)
    del later["request-status.jsonl"]
    require(later == initial and scratch_paths() == before_tmp)


def suite():
    global STAGE
    print("QA_CHILD_PASS isolation", flush=True)
    bins = HOME/"qa-elf"
    for stamp, stage in ((STAMP_A,"build-a"),(STAMP_B,"build-b")):
        STAGE = stage
        parent = bins/stamp
        parent.mkdir(parents=True,mode=0o700)
        build(stamp, parent/ASSET)
    binaries = {v: bins/v/ASSET for v in (STAMP_A,STAMP_B)}
    require(digest(binaries[STAMP_A]) != digest(binaries[STAMP_B]))
    print("QA_CHILD_PASS two-stamped-elf", flush=True)
    STAGE = "fixtures"
    revision = (HOME/"source-commit").read_text().strip()
    require(re.fullmatch(r"[a-f0-9]{40}", revision) is not None)
    private, public, trusted = keypair()
    CASE_ROOT.mkdir(mode=0o700)
    faults = ("no-trust","missing-old","bad-old-signature","old-wrong-hash","old-epoch",
              "bad-new-bytes","non-elf","wrong-arch")
    for mode in ("positive", *faults):
        populate(CASE_ROOT/mode, binaries, revision, private, public, mode)
    private.unlink()  # sign beforehand, never expose private material to the fixture server.
    STAGE = "positive"
    positive(CASE_ROOT/"positive", binaries[STAMP_A], binaries[STAMP_B], trusted)
    STAGE = "negative"
    for fault in faults:
        negative(CASE_ROOT/fault, binaries[STAMP_A], trusted, fault)
    print("QA_CHILD_PASS negative", flush=True)


if __name__ == "__main__":
    try:
        os.umask(0o077)
        namespaces()
        if sys.argv[1:] == ["bootstrap-tls"]:
            STAGE = "tls"
            tls_bootstrap()
        elif sys.argv[1:] == ["run"]:
            suite()
        elif len(sys.argv) == 3 and sys.argv[1] == "serve-fixture":
            case = Path(sys.argv[2]).resolve(strict=True)
            require(case.parent == CASE_ROOT)
            serve(Catalog(case, "v"+STAMP_B, False), TLS/"server.crt", TLS/"server.key")
        else:
            raise RuntimeError("use the isolated workflow entry point")
    except (OSError, ValueError, RuntimeError, TypeError, KeyError, sp.SubprocessError):
        print(f"QA_CHILD_FAIL {STAGE}", flush=True)
        sys.exit(1)
