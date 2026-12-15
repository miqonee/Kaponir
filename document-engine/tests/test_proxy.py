"""HTTP acceptance with the real Community binary and a local-only provider."""

import base64
import json
import os
import sys
import tempfile
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "document-engine" / "worker"))
import test_ocr_proxy as fixture
from formats import SHEET, Document, pack, unpack
from native import make


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.received.append((body, self.headers))
        if self.server.pause:
            self.server.hold.set()
            self.server.resume.wait(5)
        prompt = body["messages"][-1]["content"]
        msg = {"role": "assistant", "content": None}
        finish = "stop"
        if self.server.forced is not None:
            finish, msg = self.server.forced
        elif body.get("tools"):
            finish = "tool_calls"
            msg["tool_calls"] = [
                {
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "kaponir_edit_document",
                        "arguments": json.dumps({"edits": self.server.edits}),
                    },
                }
            ]
        elif isinstance(prompt, list):
            file = body["messages"][-2]["content"][0]["file"]
            mime, raw = file["file_data"].split(",", 1)
            blob = base64.b64decode(raw)
            if file["filename"].endswith((".docx", ".xlsx")):
                blob = pack(
                    {
                        k: v.replace(b"draft", b"approved")
                        for k, v in unpack(blob).items()
                    }
                )
            else:
                blob = blob.replace(b"draft", b"approved")
            msg["files"] = [
                {**file, "file_data": mime + "," + base64.b64encode(blob).decode()}
            ]
        else:
            msg["content"] = "plain"
        reply = {
            "id": "local",
            "model": "fixture-chat",
            "object": "chat.completion",
            "choices": [{"index": 0, "finish_reason": finish, "message": msg}],
        }
        self.send_response(self.server.status)
        self.send_header("Content-Type", self.server.mime)
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())


@unittest.skipUnless(
    os.getenv("KAPONIR_TEST_BINARY"), "set KAPONIR_TEST_BINARY to run the proxy"
)
class Gateway(unittest.TestCase):
    def setUp(self):
        server = self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.received = []
        server.status, server.mime, server.forced = 200, "application/json", None
        server.pause = False
        server.hold, server.resume = threading.Event(), threading.Event()
        server.edits = [{"id": "L1", "value": "approved"}]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        endpoint = "http://127.0.0.1:" + str(server.server_port)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.policy = Path(tmp.name) / "policy.json"
        self.rule = {
            "scope": "community",
            "endpoint": endpoint + "/v1/chat/completions",
            "connection": "default",
            "model": "fixture-chat",
            "formats": ["txt", "md", "csv", "tsv", "xlsx", "docx"],
            "verified": ["tools", "native"],
            "allow": ["tools", "native"],
            "prefer": "native",
            "native_max_bytes": 1048576,
        }
        self.configure()
        env = {
            "KAPONIR_DOCUMENT_POLICY": str(self.policy),
            "KAPONIR_DOCUMENT_JOBS": "1",
        }
        if worker := os.environ.get("KAPONIR_TEST_WORKER"):
            env["KAPONIR_DOCUMENT_WORKER"] = worker
        self.p = fixture.Proxy(
            os.environ["KAPONIR_TEST_BINARY"],
            tmp.name,
            endpoint,
            env=env,
        )
        self.addCleanup(self.p.stop)
        self.p.start()

    def configure(self, **values):
        self.policy.write_text(
            json.dumps({"version": 1, "rules": [{**self.rule, **values}]})
        )

    def call(
        self,
        mode=None,
        data=b"draft\nalice@example.org\n",
        ext="txt",
        selection=None,
        **extra,
    ):
        payload = {
            "model": "fixture-chat",
            "messages": [
                fixture.user_message(
                    {
                        "type": "file",
                        "file": {
                            "filename": "private_customer." + ext,
                            "file_data": base64.b64encode(data).decode(),
                        },
                    }
                )
            ],
            **extra,
        }
        headers = {"x-kaponir-document-mode": mode} if mode else {}
        if selection is not None:
            headers["x-kaponir-document-range"] = selection
        return self.p.call(
            "/v1/chat/completions",
            payload,
            headers=headers,
        )

    def output(self, r, mode):
        self.assertEqual(r.status, 200, r.body[:160])
        self.assertEqual(r.headers["x-kaponir-document-mode"], mode)
        message = r.json()["choices"][0]["message"]
        self.assertNotIn("tool_calls", message)
        self.assertIn("no-store", r.headers["cache-control"])
        return base64.b64decode(message["files"][0]["file_data"].split(",")[1])

    def test_native_and_tools(self):
        r = self.call()
        self.assertEqual(self.output(r, "native"), b"approved\nalice@example.org\n")
        sent = self.server.received[-1][0]["messages"][-2]["content"][0]["file"]
        self.assertNotIn("private_customer", str(sent))
        wire = base64.b64decode(sent["file_data"].split(",")[1])
        self.assertNotIn(b"alice", wire)
        self.assertIn(b"ANON_", wire)
        self.configure(allow=["tools"])
        r = self.call("auto")
        self.assertEqual(self.output(r, "tools"), b"approved\nalice@example.org\n")
        self.assertEqual(r.headers["x-kaponir-document-reason"], "native_forbidden")
        body, headers = self.server.received[-1]
        self.assertNotIn("x-kaponir-document-mode", headers)
        self.assertNotIn("file_data", str(body))
        self.assertNotIn("alice", str(body))
        self.assertIn("ANON_", str(body))
        self.assertEqual(
            body["tool_choice"]["function"]["name"], "kaponir_edit_document"
        )
        self.server.edits = [{"id": "L2", "value": "wrong"}]
        self.assertEqual(self.call().status, 502)
        self.assertEqual(len(self.server.received), 3)

    def test_no_egress_on_denial(self):
        self.configure(allow=["tools"])
        self.assertEqual(self.call("native").status, 403)
        self.assertEqual(self.call("auto", stream=True).status, 422)
        self.assertEqual(self.call("tools", tools=[{"type": "function"}]).status, 422)
        self.assertEqual(self.call("tools", top_p={"extra": "unsafe"}).status, 422)
        self.configure(model="different")
        self.assertEqual(self.call().status, 403)
        self.configure(verified=[])
        self.assertEqual(self.call().status, 422)
        self.policy.write_text("{}")
        self.assertEqual(self.call().status, 503)
        self.assertEqual(len(self.server.received), 0)
        plain = self.p.call(
            "/v1/chat/completions",
            {"model": "fixture-chat", "messages": [{"role": "user", "content": "hi"}]},
        )
        self.assertEqual(plain.json()["choices"][0]["message"]["content"], "plain")

    def test_block_unconfigured_office(self):
        self.p.stop()
        for k in ("KAPONIR_DOCUMENT_WORKER", "KAPONIR_DOCUMENT_POLICY"):
            self.p.env.pop(k, None)
        self.p.start()
        for fmt in ("docx", "xlsx"):
            self.assertEqual(self.call(None, b"fixture", fmt).status, 503)
        self.assertFalse(self.server.received)

    def test_office_roundtrip(self):
        for fmt, ids, folder in (
            ("docx", ("P1", "P2"), "word"),
            ("xlsx", ("S1:A1", "S1:B1"), "xl"),
        ):
            with self.subTest(fmt):
                fields = dict(zip(ids, ["draft", "alice@example.org"]))
                source = make(SimpleNamespace(fmt=fmt, numeric=set()), fields)
                expected = {**fields, ids[0]: "approved"}
                result = self.output(self.call(None, source, fmt), "native")
                self.assertEqual(Document(fmt, result).fields, expected)
                sent = self.server.received[-1][0]["messages"][-2]["content"][0]["file"]
                wire = Document(fmt, base64.b64decode(sent["file_data"].split(",")[1]))
                self.assertIn("ANON_", wire.fields[ids[1]])
                self.assertNotIn("alice", str(wire.parts))
                image = folder + "/media/one.png"
                original = {**unpack(source), image: b"\x89PNG\r\n\x1a\nCONFIDENTIAL"}
                with_image = pack(original)
                self.server.edits = [{"id": ids[0], "value": "approved"}]
                result = self.output(self.call(None, with_image, fmt), "tools")
                self.assertEqual(Document(fmt, result).fields, expected)
                self.assertEqual(unpack(result)[image], original[image])
                self.assertNotIn("file_data", str(self.server.received[-1][0]))
                self.assertEqual(self.call("native", with_image, fmt).status, 422)
        self.assertEqual(len(self.server.received), 4)

    def test_selected_rows_only(self):
        for fmt, ids, selection in [
            ("docx", ("P1", "P2", "P3"), "P2-2"),
            ("xlsx", ("S1:A1", "S1:A2", "S2:A2"), "S1:2-2"),
        ]:
            fields = dict(zip(ids, ["excluded", "draft", "omitted"]))
            source = make(SimpleNamespace(fmt=fmt, numeric=set()), fields)
            self.server.edits = [{"id": ids[1], "value": "approved"}]
            response = self.call("auto", source, fmt, selection)
            out = self.output(response, "tools")
            self.assertEqual(
                response.json()["choices"][0]["kaponir_document"]["range"], selection
            )
            self.assertEqual(Document(fmt, out).fields, {**fields, ids[1]: "approved"})
            body, headers = self.server.received[-1]
            self.assertNotIn("x-kaponir-document-range", headers)
            self.assertNotIn("excluded", str(body))
            self.assertNotIn("omitted", str(body))
            self.assertEqual(self.call("native", source, fmt, selection).status, 422)
            self.server.edits = [{"id": ids[2], "value": "wrong"}]
            self.assertEqual(self.call("tools", source, fmt, selection).status, 502)
        self.assertEqual(len(self.server.received), 4)

    def test_large_sheet_requires_explicit_range(self):
        parts = unpack(
            make(SimpleNamespace(fmt="xlsx", numeric=set()), {"S1:A1": "start"})
        )
        sheet = "xl/worksheets/sheet1.xml"

        def rows():
            yield f'<worksheet xmlns="{SHEET}"><sheetData>'.encode()
            for row in range(1, 100001):
                yield (
                    f'<row r="{row}"><c r="A{row}" t="n"><v>7</v></c>'
                    f'<c r="B{row}" t="n"><f>A{row}*2</f><v>14</v></c></row>'
                ).encode()
            yield b"</sheetData></worksheet>"

        parts[sheet] = b"".join(rows())
        source = pack(parts)
        self.assertEqual(self.call(None, source, "xlsx").status, 413)
        self.assertFalse(self.server.received)
        self.server.edits = [{"id": "S1:A100000", "value": "22"}]
        response = self.call("auto", source, "xlsx", "S1:99991-100000")
        result = self.output(response, "tools")
        data = self.server.received[0][0]["messages"][-2]["content"].split("\n", 1)[1]
        self.assertEqual(
            [r["id"] for r in json.loads(data)],
            [f"S1:A{i}" for i in range(99991, 100001)],
        )
        expected = (
            parts[sheet]
            .replace(b"<v>14</v>", b"")
            .replace(
                b'<c r="A100000" t="n"><v>7</v>', b'<c r="A100000" t="n"><v>22</v>'
            )
        )
        self.assertEqual(unpack(result, large_sheet=True)[sheet], expected)

    def test_capacity(self):
        self.server.pause = True
        with ThreadPoolExecutor(1) as pool:
            first = pool.submit(self.call, "tools")
            try:
                self.assertTrue(self.server.hold.wait(5))
                self.assertEqual(self.call("tools").status, 503)
            finally:
                self.server.resume.set()
            self.assertEqual(
                self.output(first.result(), "tools"), b"approved\nalice@example.org\n"
            )
        self.assertEqual(len(self.server.received), 1)

    def test_plain_client_tools_remain_client_owned(self):
        client = [
            {
                "type": "function",
                "function": {
                    "name": "user_action",
                    "parameters": {
                        "type": "object",
                        "properties": {"input": {"type": "file"}},
                    },
                },
            }
        ]
        self.server.forced = (
            "tool_calls",
            {
                "role": "assistant",
                "tool_calls": [
                    {
                        "id": "call_user",
                        "type": "function",
                        "function": {"name": "user_action", "arguments": "{}"},
                    }
                ],
            },
        )
        response = self.p.call(
            "/v1/chat/completions",
            {
                "model": "fixture-chat",
                "messages": [{"role": "user", "content": "hello"}],
                "tools": client,
                "tool_choice": "auto",
            },
        )
        self.assertEqual(response.status, 200)
        self.assertEqual(
            response.json()["choices"][0]["message"]["tool_calls"][0]["function"][
                "name"
            ],
            "user_action",
        )
        body = self.server.received[-1][0]
        self.assertEqual(body["tools"], client)
        self.assertEqual(body["tool_choice"], "auto")
        for options in (
            {"tools": client},
            {"tool_choice": "none"},
            {"parallel_tool_calls": True},
        ):
            denied = self.call("auto", **options)
            self.assertEqual(denied.status, 422)
            self.assertEqual(denied.json()["error"]["code"], "document_tools_conflict")
        self.assertEqual(len(self.server.received), 1)

    def test_no_call_refusal_empty_and_truncation(self):
        self.configure(prefer="tools")
        for reason, extra, code in [
            ("stop", {}, "document_tool_not_called"),
            ("stop", {"tool_calls": []}, "document_tool_not_called"),
            ("stop", {"refusal": "declined"}, "document_refused"),
            ("content_filter", {}, "document_refused"),
            ("length", {}, "document_incomplete"),
        ]:
            self.server.forced = (
                reason,
                {"role": "assistant", "content": "Unverified answer", **extra},
            )
            count = len(self.server.received)
            response = self.call()
            self.assertEqual(response.status, 422)
            self.assertEqual(response.json()["error"]["code"], code)
            self.assertNotIn(b"Unverified answer", response.body)
            self.assertNotIn(b"file_data", response.body)
            self.assertEqual(len(self.server.received), count + 1)
            body = self.server.received[-1][0]
            self.assertIs(body["parallel_tool_calls"], False)
            self.assertEqual(body["messages"][0]["role"], "system")
            self.assertEqual(len(body["tools"]), 1)
        self.server.forced = None
        for edits in ([], [{"id": "L1", "value": "draft"}]):
            self.server.edits = edits
            response = self.call("tools", tools=[])
            self.assertEqual(
                self.output(response, "tools"), b"draft\nalice@example.org\n"
            )
            meta = response.json()["choices"][0]["kaponir_document"]
            self.assertEqual(meta["edits"], 0)
            self.assertIs(meta["changed"], False)

    def test_single_attempt_on_upstream_error(self):
        for status, mime in [
            (429, "application/json"),
            (503, "application/json"),
            (200, "text/event-stream"),
        ]:
            self.server.status, self.server.mime = status, mime
            for mode in ("tools", "native"):
                before = len(self.server.received)
                response = self.call(mode)
                self.assertEqual(response.status, 502)
                self.assertNotIn(b"file_data", response.body)
                self.assertEqual(len(self.server.received), before + 1)


if __name__ == "__main__":
    unittest.main()
