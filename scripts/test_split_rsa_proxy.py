"""Run split-PEM roundtrips through the two Community provider adapters."""
import argparse
import base64
import copy
import json
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from test_secrets_pack_proxy import BEGIN, END, KEY, LINES, PACKS, counters, proxy


def part(text):
    return {"type": "text", "text": text}


class Capture(BaseHTTPRequestHandler):
    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.payload = payload
        content = payload["messages"][-1]["content"]
        lines = []
        for block in content:
            if block["type"] == "text":
                lines.append(block["text"])
            elif block["type"] == "file":
                lines.append(base64.b64decode(block["file"]["file_data"].split(",")[1]).decode())
            elif block["type"] == "document":
                lines.append(block["source"]["data"])
        answer = "\n".join(lines)
        reply = ({"content": [part(answer)]} if self.path == "/v1/messages" else
                 {"choices": [{"message": {"role": "assistant", "content": answer}}]})
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())

    def log_message(self, *args):
        pass


def check(binary, upstream, path):
    with tempfile.TemporaryDirectory() as home, proxy(
        binary, f"http://127.0.0.1:{upstream.server_port}", home
    ) as api:
        def send(blocks, previous=()):
            reply = api(path, {"model": "echo", "max_tokens": 1024,
                               "messages": [*previous, {"role": "user", "content": blocks}]})
            answer = (reply["content"][0]["text"] if path == "/v1/messages" else
                      reply["choices"][0]["message"]["content"])
            return upstream.payload["messages"][-1]["content"], answer

        parts = [part(line) for line in KEY.splitlines()]
        off, _ = send(parts)
        assert len(off) == len(parts) and not any(line in json.dumps(off) for line in LINES)
        assert off[0] == part(BEGIN) and off[-1] == part(END)
        _, initial_entries = counters(api, binary, home)
        api(PACKS, {"key": "secrets", "enabled": True}, "PUT")
        crlf = "\r\n".join([BEGIN, *reversed(LINES), END])
        blocks = [part("left"), *parts, *map(part, crlf.splitlines(keepends=True)),
                  *parts, part("right")]
        wire, reply = send(blocks)
        assert wire == list(map(part, ["left", "ANON_RSA_1", "ANON_RSA_2", "ANON_RSA_1", "right"]))
        assert reply == "\n".join(["left", KEY, crlf, KEY, "right"])
        event, entries = counters(api, binary, home)
        assert entries == initial_entries + 2
        assert event["usage"]["replacements"] + event["usage"]["cached_replacements"] == 3
        assert all(x not in json.dumps(event) for x in [BEGIN, END, *LINES])
        wire, reply = send([part("left " + BEGIN), *parts[1:-1], part(END + " right")])
        assert wire == [part("left ANON_RSA_1 right")] and reply == "left " + KEY + " right"
        if path == "/v1/messages":
            checkpoint = {"type": "ephemeral"}
            marked = [*parts[:-1], dict(parts[-1], cache_control=checkpoint)]
            wire, reply = send(marked)
            assert wire == [dict(part("ANON_RSA_1"), cache_control=checkpoint)] and reply == KEY
        file = Path(home) / "sample.pem"
        file.write_bytes(crlf.encode())
        if path == "/v1/messages":
            block = {"type": "document", "title": file.name, "source": {
                "type": "text", "media_type": "text/plain", "data": file.read_bytes().decode()}}
            barrier = {"type": "tool_result", "tool_use_id": "one", "content": "ok"}
        else:
            data = base64.b64encode(file.read_bytes()).decode()
            block = {"type": "file", "file": {"filename": file.name,
                     "file_data": "data:text/plain;base64," + data}}
            barrier = copy.deepcopy(block)
            barrier["file"]["file_data"] = "data:text/plain;base64,b2s="
        wire, reply = send([block])
        assert reply == crlf
        masked = (wire[0]["source"]["data"] if path == "/v1/messages" else
                  base64.b64decode(wire[0]["file"]["file_data"].split(",")[1]).decode())
        assert masked == "ANON_RSA_2"
        for blocks, prev in [
            ([*parts[:-1], barrier, parts[-1]], []),
            ([*parts[:-1], part("-----END PRIVATE KEY-----")], []),
            (parts[:-1], []),
            ([part(BEGIN + "\n" + LINES[0]), part(LINES[1] + "\n" + END)], []),
            ([parts[0], dict(parts[1], cache_control={"type": "ephemeral"}), *parts[2:]], []),
            ([*parts[:-1], part("a separate sentence."), parts[-1]], []),
            (parts[1:], [{"role": "assistant", "content": [parts[0]]}]),
        ]:
            wire, _ = send(blocks, prev)
            assert "ANON_RSA_" not in json.dumps(wire)
            assert len(wire) == len(blocks)
            assert all(line not in json.dumps(wire) for line in LINES)
            if barrier in blocks:
                assert barrier in wire


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve()
    with ThreadingHTTPServer(("127.0.0.1", 0), Capture) as upstream:
        thread = threading.Thread(target=upstream.serve_forever, daemon=True)
        thread.start()
        try:
            for path in ["/v1/messages", "/v1/chat/completions"]:
                check(binary, upstream, path)
                print("Passed", path)
        finally:
            upstream.shutdown()
            thread.join()
