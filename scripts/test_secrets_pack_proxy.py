#!/usr/bin/env python3
"""Exercise the Community pack against an isolated home and loopback echo provider."""
import argparse
import json
import os
import re
import socket
import subprocess
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener

BEGIN = "-----BEGIN RSA PRIVATE KEY-----"
END = "-----END RSA PRIVATE KEY-----"
LINES = ["Aa0Bb1Cc2Dd3Ee4Ff5Gg6Hh7Ii8Jj9Kk", "Xx0Ww1Vv2Uu3Tt4Ss5Rr6Qq7Pp8Oo9Nn"]
KEY = "\n".join([BEGIN, *LINES, END])
OTHER = "\r\n".join([BEGIN, *reversed(LINES), END])
SOURCE = "\n".join([KEY, OTHER, KEY])
PACKS = "/api/v1/ui/rule-packs"


class Echo(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        message = data["messages"][-1]
        content = message.get("content", "")
        if "tool_calls" in message:
            self.server.arguments = message["tool_calls"][0]["function"]["arguments"]
        if data["model"] == "background":
            self.server.analysis_requests.append(content)
            self.server.analysis_seen.set()
            content = '{"candidates":[]}'
        else:
            self.server.captured = content
        if isinstance(content, list):
            content = "\n".join(part["text"] for part in content)
        reply = {"choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                              "finish_reason": "stop"}]}
        if "tool_calls" in message:
            reply["choices"][0]["message"]["tool_calls"] = message["tool_calls"]
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())

    def log_message(self, *args):
        pass


@contextmanager
def proxy(binary, upstream, home):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    command = [str(binary), "--home", home]
    env = {key: value for key, value in os.environ.items() if not key.startswith("KAPONIR_")}
    env["KAPONIR_DATASET_ENABLED"] = "true"  # this disposable home exercises collection
    if not (Path(home) / "config.toml").exists():
        subprocess.run([*command, "init"], env=env, capture_output=True, check=True)
    server = subprocess.Popen([*command, "serve", "--listen", f"127.0.0.1:{port}",
                               "--openai-upstream", upstream, "--anthropic-upstream", upstream,
                               "--no-system-hint"], env=env, stdout=subprocess.DEVNULL)
    client = build_opener(ProxyHandler({}))

    def api(path, body=None, method=None):
        req = Request(f"http://127.0.0.1:{port}{path}", method=method,
                      data=None if body is None else json.dumps(body).encode(),
                      headers={"Content-Type": "application/json", "X-Kaponir-Session": "test"})
        with client.open(req, timeout=15) as result:
            return json.load(result)

    try:
        for _ in range(200):
            if server.poll() is not None:
                raise RuntimeError("proxy stopped during startup")
            try:
                api("/api/v1/ui/info")
                break
            except URLError:
                time.sleep(0.05)
        else:
            raise RuntimeError("proxy did not start")
        yield api
    finally:
        server.terminate()
        server.wait(timeout=10)


def send(api, content):
    reply = api("/v1/chat/completions", {"model": "echo", "messages": [
        {"role": "user", "content": content}]})
    return reply["choices"][0]["message"]["content"]


def counters(api, binary, home):
    event_id = max(row["id"] for row in api("/api/v1/ui/events")["events"])
    event = api(f"/api/v1/ui/events/{event_id}")
    stats = subprocess.check_output([str(binary), "--home", home, "stats"], text=True)
    entries = int(re.search(r"vault:\s+(\d+) entr", stats)[1])
    return event, entries


def check(binary, provider, enabled):
    upstream = f"http://127.0.0.1:{provider.server_port}"
    with tempfile.TemporaryDirectory() as home:
        with proxy(binary, upstream, home) as api:
            if enabled:
                pack = next(p for p in api(PACKS)["data"] if p["key"] == "secrets")
                assert not pack["enabled"]
                api(PACKS, {"key": "secrets", "enabled": True}, "PUT")
                settings = api("/api/v1/ui/analysis")["settings"]
                settings.update(enabled=True, provider="api", model="background", url=upstream + "/v1")
                api("/api/v1/ui/analysis", {"settings": settings}, "PUT")
            assert send(api, SOURCE).encode() == SOURCE.encode()
            event, entries = counters(api, binary, home)
            assert (event["usage"]["replacements"], entries) == (3, 2)
            if not enabled:
                assert provider.captured.count("ANON_SECRET_") == 3
                assert provider.captured.count(BEGIN) == provider.captured.count(END) == 3
                assert all(line not in provider.captured for line in LINES)
                parts = [{"type": "text", "text": line} for line in KEY.splitlines()]
                assert send(api, parts) == KEY
                assert [part["text"] for part in provider.captured] == [
                    BEGIN, "ANON_SECRET_3", "ANON_SECRET_4", END]
                return

            assert provider.captured == "ANON_RSA_1\nANON_RSA_2\nANON_RSA_1"
            assert send(api, SOURCE) == SOURCE  # exercise the cached message
            cached, entries = counters(api, binary, home)
            assert (cached["usage"]["cached_replacements"], entries) == (3, 2)
            assert provider.analysis_seen.wait(20), "background analysis did not reach the loopback mock"
            assert all(secret not in request for request in provider.analysis_requests
                       for secret in [BEGIN, END, *LINES])
            # OpenAI tool arguments are a JSON string inside the outer JSON request.
            args = json.dumps({"private_key": OTHER}, separators=(",", ":"))
            call = {"id": "one", "type": "function",
                    "function": {"name": "example", "arguments": args}}
            reply = api("/v1/chat/completions", {"model": "echo", "messages": [
                {"role": "assistant", "tool_calls": [call]}]})
            assert json.loads(provider.arguments) == {"private_key": "ANON_RSA_2"}
            assert reply["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] == args
            tool_event, _ = counters(api, binary, home)
            assert all(item["protected"] for item in event["usage"]["masked_items"])
            try:
                api("/api/v1/ui/review/from-event", {"event_id": event["id"], "indexes": [0]})
            except HTTPError as error:
                assert error.code == 400 and b"protected_credential" in error.read()
            else:
                raise AssertionError("protected credential accepted for review")
            # Collect an actual neighbouring finding so the export check is non-vacuous.
            email = "reviewer@example.org"
            mixed = KEY + "\ncontact " + email
            assert send(api, mixed) == mixed
            mixed_event, _ = counters(api, binary, home)
            index = next(i for i, item in enumerate(mixed_event["usage"]["masked_items"])
                         if item["original"] == email)
            finding = api("/api/v1/ui/review/from-event",
                          {"event_id": mixed_event["id"], "indexes": [index]})
            assert finding["keys"]
            collected = api("/api/v1/ui/dataset/collect",
                            {"from": "all", "request_id": "synthetic-pack-test"})
            assert collected["added"] >= 1
            dataset = api("/api/v1/ui/dataset?export=true")
            assert email in json.dumps(dataset)
            for record in [event, cached, tool_event, mixed_event, dataset, api("/api/v1/journal"),
                           api("/api/v1/ui/review")]:
                serialized = json.dumps(record)
                assert all(secret not in serialized for secret in [BEGIN, END, *LINES])

        with proxy(binary, upstream, home) as api:
            assert next(p for p in api(PACKS)["data"] if p["key"] == "secrets")["enabled"]
            api(PACKS, {"key": "secrets", "enabled": False}, "PUT")
            assert send(api, KEY) == KEY
            assert BEGIN in provider.captured and END in provider.captured
            assert "ANON_SECRET_" in provider.captured and LINES[0] not in provider.captured


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--baseline", type=Path)
    args = parser.parse_args()
    with ThreadingHTTPServer(("127.0.0.1", 0), Echo) as provider:
        provider.analysis_requests = []
        provider.analysis_seen = threading.Event()
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        try:
            check((args.baseline or args.binary).resolve(), provider, enabled=False)
            check(args.binary.resolve(), provider, enabled=True)
        finally:
            provider.shutdown()
            thread.join()
    print("Pass: 3 replacements and 2 vault entries in both modes, byte-exact echo and safe event capture.")


if __name__ == "__main__":
    main()
