"""Document contract tests, no network or external Python dependencies."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "worker"))

from formats import MAX_ROWS, MAX_TEXT, SHEET, Document, pack, unpack
from native import make
from policy import LIMIT, Rejected, choose, load
from session import NAME, Session, attachment, file_bytes

TARGET = {
    "scope": "community",
    "endpoint": "https://provider.example/v1/chat/completions",
    "connection": "default",
    "model": "example-chat",
    "requested": "auto",
    "tools": True,
}
RULE = json.loads((ROOT / "policy.example.json").read_bytes())["rules"][0]


def policy(**changes):
    return {
        tuple(TARGET[k] for k in ("scope", "endpoint", "connection", "model"))
        + (fmt,): {**RULE, "verified": ["tools", "native"], **changes}
        for fmt in RULE["formats"]
    }


def office(fmt, values):
    return make(SimpleNamespace(fmt=fmt, numeric={"S1:B1"}), values)


def native_reply(file):
    return {"finish_reason": "stop", "message": {"role": "assistant", "files": [file]}}


def tool_reply(*items, name=NAME):
    return {
        "finish_reason": "tool_calls",
        "message": {
            "role": "assistant",
            "tool_calls": [
                {
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": json.dumps(
                            {
                                "edits": [
                                    {"id": key, "value": value} for key, value in items
                                ]
                            }
                        ),
                    },
                }
            ],
        },
    }


class Chunking(unittest.TestCase):
    def setUp(self):
        self.limits = {
            "file_mib": 25,
            "chunk_fields": 1,
            "chunk_kib": 1,
            "max_parts": 10,
        }

    def test_preflight_utf8_budget_and_text_formats(self):
        for fmt, raw, ids in [
            ("txt", b"one\r\ntwo\r\n", ["L1", "L2"]),
            ("md", b"one\ntwo", ["L1", "L2"]),
            ("csv", b'"one";"two"\r\n', ["R1C1", "R1C2"]),
            ("tsv", b"one\ttwo\n", ["R1C1", "R1C2"]),
        ]:
            s = Session(policy(), attachment(fmt, raw), limits=self.limits)
            for i, key in enumerate(ids):
                self.assertEqual(s.projection(), ("one", "two")[i])
                plan = s.prepare(dict(TARGET, masked=s.projection()))
                self.assertEqual(plan["reason"], "local_chunks")
                result = s.finish(tool_reply((key, "new")))
                if not i:
                    self.assertNotIn("file", result)
            self.assertEqual(
                file_bytes(result["file"], fmt),
                raw.replace(b"one", b"new").replace(b"two", b"new"),
            )
        with self.assertRaisesRegex(Rejected, "document_field_limit"):
            Session(
                policy(), attachment("txt", ("я" * 513).encode()), limits=self.limits
            )
        with self.assertRaisesRegex(Rejected, "document_parts_limit"):
            Session(policy(), attachment("txt", b"a\n" * 11), limits=self.limits)

    def test_streaming_sheet_protects_hidden_rows_and_removes_all_formula_caches(self):
        path = "xl/worksheets/sheet1.xml"
        parts = unpack(
            office(
                "xlsx",
                {"S1:A1": "one", "S1:B1": "7", "S1:A2": "hidden", "S1:A3": "three"},
            )
        )
        parts[path] = parts[path].replace(
            b'<row r="2">', b'<row r="2" hidden="1"><c r="B2"><f>B1*2</f><v>14</v></c>'
        )
        parts["xl/media/image1.png"] = b"private"
        source = pack(parts)
        s = Session(policy(), attachment("xlsx", source), limits=self.limits)
        self.assertEqual(s.groups, [["S1:A1"], ["S1:B1"], ["S1:A3"]])
        for i, (key, value) in enumerate(
            [("S1:A1", "first"), ("S1:B1", "9"), ("S1:A3", "last")]
        ):
            plan = s.prepare(dict(TARGET, masked=s.projection()))
            self.assertNotIn("hidden", str(plan))
            self.assertNotIn("private", str(plan))
            out = s.finish(tool_reply((key, value)))
        after = unpack(file_bytes(out["file"], "xlsx"))
        self.assertEqual(after["xl/media/image1.png"], b"private")
        self.assertIn(b"hidden", after[path])
        self.assertIn(b"<f>B1*2</f>", after[path])
        self.assertNotIn(b"<v>14</v>", after[path])
        ranged = Session(policy(), attachment("xlsx", source), "S1:1-1", self.limits)
        self.assertEqual(ranged.groups, [["S1:A1"], ["S1:B1"]])


class Decisions(unittest.TestCase):
    def test_matrix(self):
        def decide(options=None, target=None, size=5, complex_=False):
            return choose(
                policy(**(options or {})),
                {**TARGET, **(target or {})},
                "xlsx",
                size,
                complex_,
            )

        self.assertEqual(decide(), ("native", "verified_native"))
        self.assertEqual(decide({"prefer": "tools"}), ("tools", "prefer_tools"))
        self.assertEqual(
            decide({"prefer": "tools"}, {"tools": False}), ("native", "verified_native")
        )
        self.assertEqual(decide(complex_=True), ("tools", "local_features"))
        self.assertEqual(decide({"native_max_bytes": 4}), ("tools", "native_size"))
        self.assertEqual(
            decide({"verified": ["tools"]}), ("tools", "native_unverified")
        )
        self.assertEqual(decide({"allow": ["tools"]}), ("tools", "native_forbidden"))
        self.assertEqual(decide(target={"requested": "tools"}), ("tools", "explicit"))
        for key in ("connection", "model", "endpoint", "scope"):
            with self.assertRaises(Rejected):
                decide(target={key: "unknown"})
        for options, target in [
            ({"allow": ["tools"]}, {"requested": "native"}),
            ({"allow": ["tools"]}, {"tools": False}),
            ({"verified": []}, {}),
            ({"verified": ["tools"]}, {"requested": "native"}),
            ({"native_max_bytes": 4}, {"requested": "native"}),
        ]:
            with self.assertRaises(Rejected):
                decide(options, target)

    def test_ambiguous_policy(self):
        self.assertEqual(len(load(ROOT / "policy.example.json")), 6)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "policy.json"
            for invalid in [
                '{"version":1,"version":1,"rules":[]}',
                json.dumps({"version": 1, "rules": [RULE, RULE]}),
                json.dumps({"version": 1, "rules": [{**RULE, "allow": ["auto"]}]}),
            ]:
                path.write_text(invalid)
                with self.assertRaises(Rejected) as cm:
                    load(path)
                self.assertEqual(cm.exception.code, "document_policy_invalid")

    def test_generated_size_checked_before_send(self):
        s = Session(policy(native_max_bytes=8), attachment("txt", b"x"))
        self.assertEqual(
            s.prepare(dict(TARGET, masked="ANON_NAME_123"))["reason"], "native_size"
        )

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux seccomp")
    def test_no_files_sockets_or_subprocesses(self):
        subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                "-c",
                """
import sys, socket, subprocess
sys.path.insert(0,sys.argv[1])
from isolation import restrict
restrict()
for fn in [lambda:open("/etc/hosts"),socket.socket,lambda:subprocess.Popen(["/bin/true"])]:
    try: fn()
    except PermissionError: continue
    raise AssertionError("syscall not blocked")
""",
                str(ROOT / "worker"),
            ],
            check=True,
        )


class Documents(unittest.TestCase):
    def test_clean_native_word_and_excel(self):
        for fmt, keys in (("docx", ["P1", "P2"]), ("xlsx", ["S1:A1", "S1:C1"])):
            with self.subTest(fmt):
                vals = dict(zip(keys, ["draft", "secret"]))
                raw = unpack(office(fmt, vals))
                raw["docProps/custom.xml"] = b"<private>local</private>"
                s = Session(policy(), attachment(fmt, pack(raw)))
                plan = s.prepare(dict(TARGET, masked="draft\nANON_NAME_123"))
                self.assertEqual(plan["mode"], "native")
                wire = Document(fmt, file_bytes(plan["content"][0]["file"], fmt))
                self.assertNotIn("docProps/custom.xml", wire.parts)
                self.assertNotIn("secret", wire.projection())
                with self.assertRaises(Rejected):
                    s.finish(
                        native_reply(
                            attachment(
                                fmt, office(fmt, {**wire.fields, keys[1]: "replace"})
                            )
                        )
                    )
                reply = office(fmt, {**wire.fields, keys[0]: "Правка & <1>"})
                restored = Document(
                    fmt,
                    file_bytes(
                        s.finish(native_reply(attachment(fmt, reply)))["file"], fmt
                    ),
                )
                self.assertEqual(restored.fields, {**vals, keys[0]: "Правка & <1>"})
                self.assertEqual(
                    restored.parts["docProps/custom.xml"], raw["docProps/custom.xml"]
                )

    def test_local_images_styles_formulas_and_hidden_values(self):
        parts = unpack(
            office("xlsx", {"S1:A1": "draft", "S1:B1": "7", "S1:A2": "hidden"})
        )
        sheet = "xl/worksheets/sheet1.xml"
        parts[sheet] = (
            parts[sheet]
            .replace(b'<row r="2">', b'<row r="2" hidden="1">')
            .replace(
                b'<c r="B1">', b'<c r="C1"><f>B1*2</f><v>14</v></c><c r="B1" s="7">'
            )
        )
        media = "xl/media/image1.png"
        parts[media] = b"\x89PNG\r\n\x1a\nprivate"
        s = Session(policy(), attachment("xlsx", pack(parts)))
        self.assertEqual(s.doc.projection(), "draft\n7")
        plan = s.prepare(dict(TARGET, masked=s.doc.projection()))
        self.assertEqual(plan["reason"], "local_features")
        for data in ("B1*2", "hidden", "private", "file_data"):
            self.assertNotIn(data, str(plan))
        for key, value in [
            ("S1:C1", "0"),
            ("S1:B1", "=A1"),
            ("S1:A2", "0"),
            ("S1:B1", "NaN"),
        ]:
            with self.assertRaises(Rejected):
                s.finish(tool_reply((key, value)))
        out = unpack(file_bytes(s.finish(tool_reply(("S1:B1", "9")))["file"], "xlsx"))
        self.assertEqual(out[media], parts[media])
        self.assertEqual(
            out[sheet],
            parts[sheet].replace(b"<v>14</v>", b"").replace(b"<v>7</v>", b"<v>9</v>"),
        )

    def test_shared_strings_preserve_hidden_references(self):
        parts = unpack(office("xlsx", {"S1:A1": "draft"}))
        path = "xl/worksheets/sheet1.xml"
        parts[path] = (
            f'<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2" hidden="1"><c r="A2" t="s"><v>0</v></c></row></sheetData></worksheet>'.encode()
        )
        parts["xl/sharedStrings.xml"] = (
            f'<sst xmlns="{SHEET}"><si><t>two refs</t></si><si><t>one</t></si></sst>'.encode()
        )
        doc = Document("xlsx", pack(parts))
        self.assertEqual(list(doc.writable), ["S1:B1"])
        self.assertEqual(
            Document("xlsx", doc.apply({"S1:B1": "edit"})).projection(),
            "two refs\nedit",
        )

    def test_split_runs_are_read_only(self):
        raw = unpack(office("docx", {"P1": "draft", "P2": "one"}))
        part = "word/document.xml"
        raw[part] = raw[part].replace(b"draft", b"dr</w:t></w:r><w:r><w:t>aft")
        doc = Document("docx", pack(raw))
        self.assertTrue(doc.complex)
        self.assertEqual(doc.projection(), "draft\none")
        self.assertEqual(list(doc.writable), ["P2"])

    def test_plain_text_and_delimiters(self):
        for fmt, body, key in [
            ("txt", b"\xef\xbb\xbfdraft\r\n\r\nlast\r\n", "L1"),
            ("md", b"draft\n\n# Another", "L1"),
            ("tsv", b"draft\ttext\r\n", "R1C1"),
            ("csv", b'draft,"a,b"\r\n', "R1C1"),
        ]:
            doc = Document(fmt, body)
            self.assertEqual(
                doc.apply({key: "updated"}), body.replace(b"draft", b"updated")
            )
            if fmt in {"csv", "tsv"}:
                for value in ["=1+2", " +A1", "@A1", "-B2", "ok\n=1"]:
                    with self.assertRaises(Rejected):
                        doc.apply({key: value})

    def test_invalid_or_ambiguous_edits(self):
        s = Session(policy(), attachment("md", b"draft\nsecret"))
        with self.assertRaises(Rejected):
            s.prepare(dict(TARGET, masked="joined"))
        s.prepare(dict(TARGET, masked="draft\nANON_NAME_1", requested="tools"))
        for bad in [
            tool_reply(("L2", "x")),
            tool_reply(("L1", "ANON_NAME_1")),
            tool_reply(("L1", "Ответ ANON_NAME_1у")),
            tool_reply(("L1", "Ответ ANON_NAME_h9a8860")),
            tool_reply(("L1", "a"), ("L1", "b")),
            tool_reply(("L1", 4)),
            tool_reply(("L1", "x"), name="other"),
            tool_reply(("L1", "x\ny")),
        ]:
            with self.assertRaises(Rejected):
                s.finish(bad)

    def test_csv_locales_and_lexical_preservation(self):
        for source, expected in [
            (
                b'\xef\xbb\xbf"status";"price"\ndraft;10,20',
                b'\xef\xbb\xbf"status";"price"\n"approved, OK";10,20',
            ),
            (
                b'"status",note\r\n"draft","a ""quoted"" word"\n',
                b'"status",note\r\n"approved, OK","a ""quoted"" word"\n',
            ),
        ]:
            doc = Document("csv", source)
            changed = doc.apply({"R2C1": "approved, OK"})
            self.assertEqual(changed, expected)
            self.assertEqual(
                Document("csv", changed).fields, {**doc.fields, "R2C1": "approved, OK"}
            )

    def test_hidden_default_and_zero_size_cells(self):
        parts = unpack(
            office("xlsx", {"S1:A1": "visible", "S1:B1": "2", "S1:A2": "private"})
        )
        sheet = "xl/worksheets/sheet1.xml"
        parts[sheet] = (
            parts[sheet]
            .replace(
                b"<sheetData>",
                b'<sheetFormatPr zeroHeight="1"/><cols><col min="2" max="2" width="0"/></cols><sheetData>',
            )
            .replace(b'<row r="1">', b'<row r="1" hidden="0">')
        )
        self.assertEqual(Document("xlsx", pack(parts)).fields, {"S1:A1": "visible"})

    def test_range_boundaries_and_cache_invalidation(self):
        fields = {"S1:A1": "draft", "S1:B2": "old", "S2:A4": "other"}
        parts = unpack(office("xlsx", fields))
        path = "xl/worksheets/sheet1.xml"
        parts[path] = parts[path].replace(
            b'<row r="1">', b'<row r="1"><c r="Z1"><f>2*B2</f><v>123</v></c>'
        )
        blob = pack(parts)
        for wrong in (
            "P1-2",
            "S1:0-4",
            "S1:2-1",
            "S1:1-2049",
            "S2:2-3",
            "S0:1-2",
            "S1:2-2,3",
        ):
            with self.assertRaises(Rejected):
                Document("xlsx", blob, wrong)
        doc = Document("xlsx", blob, "S1:2-2")
        self.assertEqual(doc.fields, {"S1:B2": "old"})
        edited = doc.apply({"S1:B2": "new"})
        self.assertEqual(
            unpack(edited)[path],
            parts[path].replace(b"old", b"new").replace(b"<v>123</v>", b""),
        )
        self.assertEqual(Document("xlsx", edited).fields, {**fields, "S1:B2": "new"})

    def test_bad_packages_and_limits(self):
        parts = unpack(office("docx", {"P1": "Text"}))
        for k, v in [
            ("../a.xml", b""),
            ("word/vbaProject.bin", b""),
            ("test.xml", b"<!DOCTYPE x>"),
            ("a.rels", b'<r><link TargetMode="External"/></r>'),
        ]:
            with self.assertRaises(Rejected):
                Document("docx", pack({**parts, k: v}))
        for blob in [
            b"x" * (LIMIT + 1),
            b"y" * (MAX_TEXT + 1),
            b"x\n" * (MAX_ROWS + 1),
        ]:
            with self.assertRaises(Rejected):
                Document("txt", blob)


if __name__ == "__main__":
    unittest.main()
