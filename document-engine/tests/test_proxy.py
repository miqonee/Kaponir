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

    def do_GET(self):
        if self.path != "/v1/models":
            return self.send_error(404)
        self.server.catalog_headers = self.headers
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"fixture-chat"},{"id":"second"}]}')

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
            edits = self.server.edits
            if callable(edits):
                edits = edits(
                    json.loads(body["messages"][-2]["content"].split("\n", 1)[1])
                )
            if getattr(self.server, "probe", False):
                row = json.loads(body["messages"][-2]["content"].split("\n", 1)[1])[0]
                edits = (
                    []
                    if "exactly as it is" in str(prompt)
                    else [{"id": row["id"], "value": "approved"}]
                )
            msg["tool_calls"] = [
                {
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "kaponir_edit_document",
                        "arguments": json.dumps({"edits": edits}),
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
        if hasattr(self.server, "usage"):
            reply["usage"] = self.server.usage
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

    def test_chunked_end_to_end(self):
        self.p.stop()
        self.p.env.pop("KAPONIR_DOCUMENT_POLICY")
        self.p.start()
        api = "/api/v1/ui/documents"
        self.assertEqual(self.p.call(api).json()["max_file_mib"], 25)
        rule = {
            k: v
            for k, v in self.rule.items()
            if k not in ("scope", "endpoint", "verified")
        }
        limits = {
            "enabled": True,
            "file_mib": 25,
            "chunk_fields": 2,
            "chunk_kib": 1,
            "max_parts": 3,
        }
        draft = {
            "revision": 0,
            "mode": "auto",
            "jobs": 1,
            "rules": [rule],
            "limits": limits,
        }
        for key, bad in [
            ("file_mib", 26),
            ("chunk_kib", 0),
            ("chunk_fields", 2049),
            ("max_parts", 4097),
        ]:
            self.assertEqual(
                self.p.call(api, {**draft, "limits": {**limits, key: bad}}).status, 422
            )
        saved = self.p.call(api, draft).json()["settings"]
        self.assertEqual(saved["limits"], limits)
        self.server.probe = True
        for fmt in ["txt", "docx", "xlsx"]:
            q = {
                "index": 0,
                "revision": saved["revision"],
                "mode": "tools",
                "format": fmt,
            }
            saved = self.p.call(api + "/check", q).json()["settings"]
            self.assertTrue(saved["routes"][0]["checks"][-1]["ok"])
        self.server.probe = False
        self.server.received.clear()
        self.server.usage = {
            "total_tokens": 42,
            "prompt_tokens_details": {"cached_tokens": 4},
        }
        self.server.edits = lambda rows: [{"id": rows[0]["id"], "value": "approved"}]
        raw = b"draft\nalice@example.org\ndraft\nbob@example.org\ndraft\n"
        for content in [b"too many\n" * 7, b"oversize" * 140]:
            r = self.call("auto", content)
            self.assertEqual(r.status, 413)
        self.assertEqual(self.call("native", raw).status, 422)
        self.assertFalse(self.server.received)
        for fmt in ("txt", "docx", "xlsx"):
            with self.subTest(fmt=fmt):
                self.server.received.clear()
                if fmt == "txt":
                    blob = raw
                else:
                    fields = {
                        ("P" if fmt == "docx" else "S1:A") + str(i): v
                        for i, v in enumerate(raw.decode().splitlines(), 1)
                    }
                    blob = make(SimpleNamespace(fmt=fmt, numeric=set()), fields)
                r = self.call("auto", blob, fmt)
                result = self.output(r, "tools")
                if fmt == "txt":
                    self.assertEqual(result, raw.replace(b"draft", b"approved"))
                else:
                    self.assertEqual(
                        Document(fmt, result).fields,
                        {
                            k: ("approved" if v == "draft" else v)
                            for k, v in fields.items()
                        },
                    )
                self.assertEqual(r.headers["x-kaponir-document-parts"], "3")
                self.assertEqual(r.headers["x-kaponir-document-reason"], "local_chunks")
                self.assertEqual(r.json()["choices"][0]["kaponir_document"]["edits"], 3)
                self.assertEqual(
                    r.json()["usage"],
                    {
                        "total_tokens": 126,
                        "prompt_tokens_details": {"cached_tokens": 12},
                    },
                )
                self.assertEqual(len(self.server.received), 3)
                self.assertNotIn("example.org", str(self.server.received))
                self.assertNotIn("file_data", str(self.server.received))
        # A valid first edit cannot escape when a later part targets the wrong id.
        self.server.received.clear()
        self.server.edits = [{"id": "L1", "value": "approved"}]
        failure = self.call("tools", raw)
        self.assertEqual(failure.status, 502)
        self.assertNotIn(b"file_data", failure.body)
        self.assertEqual(len(self.server.received), 2)
        self.server.received.clear()

        def stop_after_first(rows):
            self.server.forced = (
                "stop",
                {"role": "assistant", "content": "not a tool"},
            )
            return []

        self.server.edits = stop_after_first
        refused = self.call("tools", raw)
        self.assertEqual(refused.status, 422)
        self.assertIn(b"document_tool_not_called", refused.body)
        self.assertEqual(len(self.server.received), 2)
        self.server.forced = None
        self.server.edits = []
        self.assertEqual(self.output(self.call("auto", raw), "tools"), raw)
        # Per-file size is enforced even for inline range requests.
        self.assertEqual(
            self.p.call(
                api,
                {
                    **draft,
                    "revision": saved["revision"],
                    "limits": {**limits, "file_mib": 1},
                },
            ).status,
            200,
        )
        self.assertEqual(self.call("auto", b"x" * 1048577, "docx", "P1-1").status, 413)

    def test_managed_settings_and_live_checks(self):
        self.p.stop()
        self.p.env.pop("KAPONIR_DOCUMENT_POLICY")
        self.p.start()
        api = "/api/v1/ui/documents"
        self.assertEqual(self.p.call(api, auth=False).status, 401)
        state = self.p.call(api).json()
        self.assertEqual(state["settings"]["mode"], "disabled")
        self.assertEqual(state["connections"][0]["id"], "default")
        rule = {
            k: v
            for k, v in self.rule.items()
            if k not in ("scope", "endpoint", "verified")
        }
        draft = {"revision": 0, "mode": "auto", "jobs": 1, "rules": [rule]}
        for patch in [
            {"jobs": 2},
            {"rules": [rule, rule]},
            {"rules": [{**rule, "verified": ["tools"]}]},
            {"rules": [{**rule, "endpoint": "https://invalid.example"}]},
        ]:
            self.assertIn(self.p.call(api, {**draft, **patch}).status, [400, 422])
        resp = self.p.call(api, draft)
        self.assertEqual(resp.status, 200, resp.body[:256])
        self.assertEqual(self.p.call(api, draft).status, 409)
        self.assertEqual(self.call("auto").status, 422)
        self.assertFalse(self.server.received)
        self.server.probe = True
        rev = 1
        for fmt in rule["formats"]:
            for mode in ("tools", "native"):
                q = {"index": 0, "revision": rev, "format": fmt, "mode": mode}
                checked = self.p.call(api + "/check", q)
                self.assertEqual(checked.status, 200, checked.body[:300])
                data = checked.json()["settings"]
                check = data["routes"][0]["checks"][-1]
                self.assertTrue(check["ok"], check)
                rev = data["revision"]
        self.assertEqual(len(self.server.received), 18)
        self.assertNotIn(fixture.TOKEN, str(self.server.received))
        self.p.stop()
        self.p.start()
        self.server.probe = False
        self.assertEqual(
            self.output(self.call("auto"), "native"), b"approved\nalice@example.org\n"
        )
        self.server.forced = ("stop", {"role": "assistant", "content": "pretend"})
        data = self.p.call(
            api + "/check",
            {"index": 0, "revision": rev, "format": "txt", "mode": "tools"},
        ).json()["settings"]
        self.assertEqual(
            data["routes"][0]["checks"][-1]["error"], "document_tool_not_called"
        )
        self.assertEqual(self.call("tools").status, 422)
        changed = self.p.call(
            api,
            {
                **draft,
                "revision": data["revision"],
                "rules": [{**rule, "model": "other"}],
            },
        ).json()
        self.assertFalse(changed["settings"]["routes"][0]["checks"])

    def test_all_models_require_independent_checks(self):
        api = "/api/v1/ui/documents"
        self.p.stop()
        self.p.env.pop("KAPONIR_DOCUMENT_POLICY")
        self.p.start()
        req = {"connection": "default"}
        self.assertEqual(
            self.p.call(api + "/models", req).json()["models"],
            ["fixture-chat", "second"],
        )
        self.assertIsNone(self.server.catalog_headers.get("Authorization"))
        self.assertEqual(
            self.p.call(
                api + "/models", {**req, "endpoint": "https://invalid.example"}
            ).status,
            422,
        )
        rule = {
            **req,
            "all_models": True,
            "formats": ["txt", "md"],
            "allow": ["tools", "native"],
            "prefer": "native",
            "native_max_bytes": 1048576,
        }
        draft = {"mode": "auto", "revision": 0, "jobs": 1, "rules": [rule]}
        single = {**rule, "all_models": False, "model": "fixture-chat"}
        for rules in (
            [rule, rule],
            [single, rule],
            [rule, single],
            [{**rule, "model": "second"}],
        ):
            self.assertEqual(self.p.call(api, {**draft, "rules": rules}).status, 422)
        self.assertEqual(self.p.call(api, draft).status, 200)
        q = {"revision": 1, "index": 0, "mode": "native", "format": "txt"}
        for invalid in (q, {**q, "model": "*"}, {**q, "model": ""}):
            self.assertEqual(self.p.call(api + "/check", invalid).status, 422)
        self.assertFalse(self.server.received)

        def check(rev, model, ok):
            query = {**q, "revision": rev, "model": model}
            data = self.p.call(api + "/check", query).json()["settings"]
            checks = data["routes"][0]["checks"]
            self.assertEqual(checks[-1]["model"], model)
            self.assertEqual(checks[-1]["ok"], ok)
            self.assertEqual(self.server.received[-1][0]["model"], model)
            return checks

        check(1, "fixture-chat", True)
        self.assertEqual(self.call("auto", model="second").status, 422)
        self.assertEqual(self.call("auto", ext="md").status, 422)
        self.assertEqual(self.call("tools").status, 422)
        self.assertEqual(len(self.server.received), 1)
        self.assertEqual(len(check(2, "second", True)), 2)
        self.server.forced = ("stop", {"role": "assistant", "content": "no file"})
        self.assertEqual(len(check(3, "fixture-chat", False)), 2)
        self.server.forced = None
        self.p.stop()
        self.p.start()
        self.assertEqual(self.call("auto").status, 422)
        self.assertEqual(self.call("auto", model="new-model").status, 422)
        self.assertEqual(len(self.server.received), 3)
        self.output(self.call("auto", model="second"), "native")
        self.assertEqual(self.server.received[-1][0]["model"], "second")

    def test_checks_obey_installed_policy_and_use_only_saved_credentials(self):
        api = "/api/v1/ui/documents"
        key = "mock-provider-key"
        conn = self.p.call(
            "/api/v1/ui/connections",
            {
                "name": "Lab",
                "base_url": self.rule["endpoint"].removesuffix("/v1/chat/completions"),
                "api_key": key,
                "kind": "openai",
                "models": ["fixture-chat"],
            },
        )
        self.assertEqual(conn.status, 200, conn.body[:180])
        connection = conn.json()["id"]
        self.assertEqual(
            self.p.call(api + "/models", {"connection": connection}).status, 422
        )
        self.assertFalse(hasattr(self.server, "catalog_headers"))
        route = {
            k: v
            for k, v in self.rule.items()
            if k not in ("scope", "endpoint", "verified")
        }
        route["connection"] = connection
        draft = {"mode": "auto", "revision": 0, "jobs": 1, "rules": [route]}
        denied = self.p.call(
            api, {**draft, "rules": [{**route, "model": "not-listed"}]}
        )
        self.assertEqual(denied.status, 422)
        data = self.p.call(api, draft).json()
        self.assertNotIn(key, str(data))
        self.assertTrue(data["external"])
        self.server.probe = True

        def check(rev):
            q = {"index": 0, "revision": rev, "mode": "tools", "format": "docx"}
            return self.p.call(api + "/check", q).json()["settings"]["routes"][0][
                "checks"
            ][-1]

        self.assertEqual(check(1)["error"], "document_route_denied")
        self.assertFalse(self.server.received)
        self.configure(connection=connection)
        self.assertTrue(check(2)["ok"])
        self.assertEqual(len(self.server.received), 2)
        for body, headers in self.server.received:
            self.assertEqual(headers.get("Authorization"), "Bearer " + key)
            self.assertNotIn(fixture.TOKEN, str(headers))
            self.assertNotIn(key, str(body))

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
