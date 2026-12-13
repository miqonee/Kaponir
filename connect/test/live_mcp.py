"""Test both MCP roles over stdio with a disposable Community server and synthetic data."""
from contextlib import contextmanager
import json
from pathlib import Path
import os
import argparse
import selectors
import subprocess
import sys
import tempfile

from live_clients import BASE, EMAIL, SECRET, CLI, TEXT, community, setup


def upstream():
    assert "KAPONIR_CONNECT_KEY" not in os.environ
    for line in sys.stdin:
        msg = json.loads(line)
        command = msg["method"]
        if "id" not in msg:
            continue
        answer = {"jsonrpc": "2.0", "id": msg["id"]}
        if command == "initialize":
            result = {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}, "resources": {}}}
        elif command == "tools/list":
            result = {"tools": [{"name": "fixture_read", "description": EMAIL,
                                "inputSchema": {"type": "object", "properties": {}}}]}
        elif command == "resources/read":
            result = {"contents": [{"uri": "fixture://test", "text": TEXT}]}
        elif msg["params"]["name"] == "fail":
            answer["error"] = {"code": -32000, "message": TEXT, "data": {"partial": EMAIL}}
            print(json.dumps(answer), flush=True)
            continue
        else:
            data = {"owner": EMAIL, "rows": [{"password": SECRET}]}
            result = {"content": [{"type": "text", "text": json.dumps(data)}],
                      "structuredContent": data, "_meta": {"private": TEXT}}
        answer["result"] = result
        print(json.dumps(answer), flush=True)


@contextmanager
def client(home, args):
    proc = subprocess.Popen(["node", CLI, "mcp", *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, cwd=home, env=dict(BASE, HOME=str(home)))
    seq = 0
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ)

        def call(method, **params):
            nonlocal seq
            seq += 1
            msg = dict(jsonrpc="2.0", method=method, id=seq, params=params)
            proc.stdin.write((json.dumps(msg) + "\n").encode())
            proc.stdin.flush()
            assert selector.select(timeout=30), "MCP timeout"
            line = proc.stdout.readline().decode()
            assert EMAIL not in line and SECRET not in line and "_meta" not in line
            result = json.loads(line)
            assert result["id"] == seq
            return result

        try:
            call("initialize", protocolVersion="2025-11-25", clientInfo={"name": "test", "version": "1"},
                 capabilities={})
            yield call
        finally:
            proc.stdin.close()
            proc.wait(timeout=5)
            assert proc.returncode == 0
            assert not proc.stderr.read()


def exercise(service):
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        setup(home, service, dict(BASE, HOME=tmp))
        root = home / "project"
        root.mkdir()
        (root / "file.txt").write_text(TEXT)
        (root / "file.json").write_text(json.dumps({"owner": EMAIL, "password": SECRET}))
        with client(home, ["--root", str(root)]) as rpc:
            for name in ["file.txt", "file.json"]:
                result = rpc("tools/call", name="kaponir_read", arguments={"path": name})["result"]
                text = result["content"][0]["text"]
                assert "ANON_EMAIL_" in text and "ANON_SECRET_" in text
                if name.endswith(".json"):
                    json.loads(text)
            data = rpc("tools/call", name="kaponir_search", arguments={"query": "ANON_EMAIL_"})
            assert len(json.loads(data["result"]["content"][0]["text"])["hits"]) == 2
            print("PASS MCP server, text and JSON, masked search", flush=True)
        with client(home, ["--", sys.executable, str(Path(__file__).resolve()), "--peer"]) as rpc:
            assert "ANON_EMAIL_" in rpc("tools/list")["result"]["tools"][0]["description"]
            result = rpc("tools/call", name="read", arguments={})["result"]
            assert "ANON_SECRET_" in result["structuredContent"]["rows"][0]["password"]
            assert "ANON_EMAIL_" in result["content"][0]["text"]
            result = rpc("resources/read", uri="fixture://test")["result"]
            assert "ANON_EMAIL_" in result["contents"][0]["text"]
            assert "error" in rpc("tools/call", name="fail", arguments={})
            # No ongoing process may switch to a replacement key mid-session.
            (home / "fixture-key").write_text("different-key")
            assert "error" in rpc("tools/call", name="read", arguments={})
            print("PASS MCP gateway, descriptors, nested objects, resources, errors and key change", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--community")
    parser.add_argument("--peer", action="store_true")
    args = parser.parse_args()
    if args.peer:
        upstream()
    else:
        with community(args.community) as service:
            exercise(service)
