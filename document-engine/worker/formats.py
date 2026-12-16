"""Bounded, position-preserving editors. Never extract ZIP entries to disk."""

import csv
import io
import re
import zipfile
from collections import Counter, defaultdict
from decimal import Decimal, InvalidOperation
from xml.etree import ElementTree as ET
from xml.parsers import expat

from policy import LIMIT, require

WORD = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
SHEET = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
W, X = "{" + WORD + "}", "{" + SHEET + "}"
MAX_TEXT = 30 * 1024
MAX_ROWS = 2048
MAX_FIELDS = 524288
RANGE_LIMIT = 4 * 1024 * 1024


def escape(text):
    # Only text nodes are rewritten. Avoid importing the entire SAX URL stack.
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def delimited(text, fmt, max_rows=MAX_ROWS):
    """Track exact positions, including quotes. Leave untouched cells and line endings intact."""
    delimiter = "\t" if fmt == "tsv" else ","
    if fmt == "csv":
        # Russian Excel often exports a semicolon-separated header and decimal commas.
        header = next((s for s in io.StringIO(text, newline="") if s.strip()), "")
        require(len(header) <= MAX_TEXT * 3, "document_limit")
        plain = re.sub(r'"(?:[^"]|"")*"', "", header)
        if ";" in plain and "," not in plain:
            delimiter = ";"
    rows, positions = [], {}
    cursor = 0
    for i, line in enumerate(io.StringIO(text, newline="")):
        require(i < max_rows, "document_limit")
        raw = line.rstrip("\r\n")
        row = next(csv.reader([raw], delimiter=delimiter, strict=True))
        require(len(row) <= 256, "document_limit")
        offset = 0
        for j, value in enumerate(row):
            quoted = raw.startswith('"', offset)
            token = '"' + value.replace('"', '""') + '"' if quoted else value
            end = offset + len(token)
            require(
                raw[offset:end] == token and (end == len(raw) or raw[end] == delimiter)
            )
            require(
                len(positions) < max_rows,
                "document_limit",
            )
            positions[(i, j)] = (cursor + offset, cursor + end, quoted)
            offset = end + 1
        rows.append(row)
        cursor += len(line)
    return delimiter, rows, positions


def unpack(blob, *, large_sheet=False, expanded_mib=None):
    with zipfile.ZipFile(io.BytesIO(blob)) as z:
        entries = z.infolist()
        require(
            len(entries) <= 512
            and sum(x.file_size for x in entries)
            <= (expanded_mib or (32 if large_sheet else 12)) * 1024 * 1024,
            "document_limit",
        )
        files = {}
        for e in entries:
            name = e.filename
            require(
                e.orig_filename == name
                and not name.startswith("/")
                and "\\" not in name
                and ".." not in name.split("/")
            )
            require(not e.flag_bits & 1 and e.compress_type in (0, 8))
            if e.is_dir():
                continue
            require(name not in files)
            require(
                name.endswith((".xml", ".rels"))
                or re.fullmatch(
                    r"(?:word|xl)/media/[^/]+\.(?:png|jpeg|jpg|webp)",
                    name,
                    re.IGNORECASE,
                ),
                "unsupported_document",
            )
            with z.open(e) as member:
                data = member.read(e.file_size + 1)
                require(len(data) == e.file_size)
            if name.endswith((".xml", ".rels")):
                data.decode("utf-8-sig")
                require(
                    b"\0" not in data
                    and b"<!DOCTYPE" not in data
                    and b"<!ENTITY" not in data
                )
                if name.endswith(".rels"):
                    require(
                        not any(
                            n.get("TargetMode", "").lower() == "external"
                            for n in ET.fromstring(data)
                        ),
                        "unsupported_document",
                    )
            files[name] = data
        require("[Content_Types].xml" in files and "_rels/.rels" in files)
        require(
            b"macroenabled" not in files["[Content_Types].xml"].lower(),
            "unsupported_document",
        )
        return files


def pack(entries):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as z:
        for path, data in entries.items():
            z.writestr(path, data)
    return output.getvalue()


def parse(raw, rows=None, caches=None):
    """Track XML byte offsets. Serializing a tree can break Office namespace bindings."""
    parser = expat.ParserCreate("UTF-8", namespace_separator="}")
    tree = ET.TreeBuilder()
    offsets = {}
    stack = []
    # Entry size alone does not bound the in-memory cost of many short tags.
    # Unselected worksheet rows stream past start() without consuming this budget.
    nodes_left = 120_000

    def name(q):
        return "{" + q if "}" in q else q

    def start(tag, attrs):
        nonlocal nodes_left
        nodes_left -= 1
        require(nodes_left >= 0, "document_limit")
        require(len(stack) < 96)
        stack.append(parser.CurrentByteIndex)
        tree.start(name(tag), {name(k): v for k, v in attrs.items()})

    def end(tag):
        node = tree.end(name(tag))
        i, j = stack.pop(), parser.CurrentByteIndex
        if node.tag in {W + "t", X + "t", X + "v"} and raw[j : j + 2] == b"</":
            a = raw.find(b">", i, j)
            b = raw.find(b">", j)
            require(i < a < j <= b and not len(node))
            offsets[node] = (i, a + 1, j, b + 1)

    parser.StartElementHandler = start
    parser.EndElementHandler = end
    parser.CharacterDataHandler = tree.data
    if rows is not None:
        filter_rows(parser, rows, caches, raw, tree, start, end)
    for i in range(0, len(raw), 65536):
        parser.Parse(raw[i : i + 65536], False)
    parser.Parse(b"", True)
    return tree.close(), offsets


def filter_rows(parser, rows, caches, raw, tree, start, end):
    """Stream past other rows. Their formulas may still depend on a selected cell."""
    row, cell, formula, value = (SHEET + "}" + name for name in ("row", "c", "f", "v"))
    depth = 0
    calculated = False
    value_start = None

    def select(tag, attrs):
        nonlocal depth, calculated, value_start
        if depth:
            require(depth < 96)
            depth += 1
            if tag == cell:
                calculated = False
                value_start = None
            elif tag == formula:
                calculated = True
            elif tag == value and calculated:
                value_start = parser.CurrentByteIndex
            return
        if tag == row and int(attrs["r"]) not in rows:
            depth = 1
            parser.CharacterDataHandler = None
            return
        start(tag, attrs)

    def close(tag):
        nonlocal depth, value_start
        if not depth:
            end(tag)
            return
        if tag == value and value_start is not None:
            i = parser.CurrentByteIndex
            if raw[i : i + 2] == b"</":
                j = raw.find(b">", i)
                require(j > i)
                caches.append((value_start, j + 1, b""))
            value_start = None
        depth -= 1
        if not depth:
            parser.CharacterDataHandler = tree.data

    parser.StartElementHandler = select
    parser.EndElementHandler = close


def regions(raw, root, paths):
    """Build only one record at a time. Paths are relative to the XML root.
    Word paragraphs can also occur inside tables or nested text boxes.
    """
    parser = expat.ParserCreate("UTF-8", namespace_separator="}")
    stack = []
    ready = []
    tree = None
    nodes = 0

    def start(tag, attrs):
        nonlocal tree, offsets, depth, nodes
        tag = "{" + tag if "}" in tag else tag
        require(len(stack) < 96, "document_limit")
        if not stack:
            require(tag == root)
        if (
            tree is None
            and tag in (W + "tbl", W + "fldChar", W + "instrText", W + "drawing")
            and root == W + "document"
        ):
            ready.append((ET.Element(tag), {}))
        if tree is None and (
            tag == W + "p"
            and root == W + "document"
            or any(
                path[-1] == tag
                and len(path) == len(stack)
                and all(stack[i + 1][0] == q for i, q in enumerate(path[:-1]))
                for path in paths
            )
        ):
            tree = ET.TreeBuilder()
            depth = len(stack)
            offsets = {}
            nodes = 0
            parser.CharacterDataHandler = tree.data
        stack.append((tag, parser.CurrentByteIndex))
        if tree is not None:
            nodes += 1
            require(nodes <= 120_000, "document_limit")
            tree.start(tag, {("{" + k if "}" in k else k): v for k, v in attrs.items()})

    def end(_):
        nonlocal tree
        tag, i = stack.pop()
        if tree is None:
            return
        node = tree.end(tag)
        j = parser.CurrentByteIndex
        if tag in (W + "t", X + "t", X + "v") and raw[j : j + 2] == b"</":
            a = raw.find(b">", i, j)
            b = raw.find(b">", j)
            require(i < a < j <= b and not len(node))
            offsets[node] = (i, a + 1, j, b + 1)
        if len(stack) == depth:
            ready.append((tree.close(), offsets))
            parser.CharacterDataHandler = None
            tree = None

    depth, offsets = 0, {}
    parser.StartElementHandler = start
    parser.EndElementHandler = end
    for i in range(0, len(raw), 65536):
        parser.Parse(raw[i : i + 65536], False)
        yield from ready
        ready.clear()
    parser.Parse(b"", True)
    yield from ready


def selection_rows(fmt, selection):
    if selection is None:
        return None, None
    match = re.fullmatch(
        r"(P|S([1-9][0-9]?):)([1-9][0-9]{0,6})-([1-9][0-9]{0,6})", selection
    )
    require(match and fmt == ("xlsx" if match[2] else "docx"), "unsupported_document")
    first, last = int(match[3]), int(match[4])
    require(first <= last and last - first < MAX_ROWS, "document_limit")
    return int(match[2] or 0), range(first, last + 1)


def lines(blob):
    return blob.decode("utf-8-sig").splitlines(keepends=True)


def safe_number(s):
    try:
        return bool(
            re.fullmatch(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[Ee][+-]?[0-9]{1,3})?", s)
            and len(s) <= 64
            and abs(Decimal(s)) <= Decimal("1e308")
        )
    except InvalidOperation:
        return False


class Document:
    def __init__(self, fmt, blob, selection=None, limits=None):
        self.sheet, self.selected = selection_rows(fmt, selection)
        self.limit = RANGE_LIMIT if selection is not None else LIMIT
        self.limits = limits
        self.capacity = MAX_ROWS
        self.text_size = 0
        if limits:
            self.limit = limits["file_mib"] << 20
            self.capacity = MAX_FIELDS
        require(0 < len(blob) <= self.limit, "document_limit")
        self.fmt, self.blob = fmt, blob
        self.fields = {}
        self.writable = {}
        self.numeric = set()
        self.caches = defaultdict(list)
        self.complex = False
        if fmt in ("docx", "xlsx"):
            self.parts = unpack(
                blob,
                large_sheet=fmt == "xlsx" and selection is not None,
                expanded_mib=min(192, max(32, limits["file_mib"] * 4))
                if limits
                else None,
            )
            self.complex = (
                selection is not None
                or len(blob) > LIMIT
                or any("/media/" in p for p in self.parts)
            )
            if fmt == "docx":
                self.word()
            else:
                self.excel()
        elif fmt in ("txt", "md"):
            if limits:
                require(
                    blob.count(b"\n") + blob.count(b"\r") <= 2 * MAX_FIELDS,
                    "document_limit",
                )
            self.rows = lines(blob)
            for i, row in enumerate(self.rows, 1):
                text = row.rstrip("\r\n")
                if text:
                    self.add(f"L{i}", text, i - 1)
        else:
            self.text = blob.decode("utf-8-sig")
            self.delimiter, self.rows, spans = delimited(self.text, fmt, self.capacity)
            for i, row in enumerate(self.rows):
                for j, s in enumerate(row):
                    self.add(f"R{i + 1}C{j + 1}", s, spans[(i, j)])
        require(
            self.fields and (limits or len(self.projection().encode()) <= MAX_TEXT),
            "document_limit",
        )

    def add(self, key, s, locator=None):
        require(key not in self.fields and not any(c in s for c in "\r\n\0"))
        self.text_size += len(s.encode()) + 1
        require(
            len(self.fields) < self.capacity and self.text_size <= 32 << 20,
            "document_limit",
        )
        if self.limits:
            require(
                len(self.fields)
                < self.limits["chunk_fields"] * self.limits["max_parts"],
                "document_parts_limit",
            )
        self.fields[key] = s
        if locator is not None:
            self.writable[key] = locator

    def segments(self):
        """Plan the complete job before the first billable call. Never split a value."""
        if not self.limits:
            return [list(self.fields)]
        limits = self.limits
        budget = limits["chunk_kib"] * 1024
        groups = []
        current = []
        size = 0
        for key, value in self.fields.items():
            n = len(value.encode())
            require(n <= budget, "document_field_limit")
            if len(current) == limits["chunk_fields"] or size + n > budget:
                groups.append(current)
                require(len(groups) < limits["max_parts"], "document_parts_limit")
                current = []
                size = 0
            current.append(key)
            size += n + 1
        groups.append(current)
        self.complex |= len(groups) > 1 or len(self.blob) > LIMIT
        return groups

    def projection(self):
        # No XML, links, filename, formula code, metadata or media is exposed.
        return "\n".join(self.fields.values())

    def word(self):
        part = "word/document.xml"
        if self.limits:
            records = regions(self.parts[part], W + "document", [])
        else:
            root, offset = parse(self.parts[part])
            require(root.tag == W + "document")
            records = [(root, offset)]
        i = 0
        for root, offset in records:
            self.complex |= any(
                n.tag in {W + "tbl", W + "fldChar", W + "instrText", W + "drawing"}
                for n in root.iter()
            )
            for p in root.iter(W + "p"):
                i += 1
                if self.selected is not None and i not in self.selected:
                    continue
                if p.find(".//" + W + "p") is not None:
                    self.complex = True
                    continue
                if any(
                    n.tag
                    in {
                        W + "vanish",
                        W + "webHidden",
                        W + "fldSimple",
                        W + "fldChar",
                        W + "del",
                        W + "instrText",
                    }
                    for n in p.iter()
                ):
                    self.complex = True
                    continue
                nodes = list(p.iter(W + "t"))
                if not nodes:
                    continue
                locator = None
                if len(nodes) == 1 and nodes[0] in offset:
                    locator = (part, *offset[nodes[0]][1:3])
                else:
                    self.complex = True
                self.add(f"P{i}", "".join(n.text or "" for n in nodes), locator)

    def excel(self):
        book = ET.fromstring(self.parts["xl/workbook.xml"])
        require(book.tag == X + "workbook")
        sheets = book.findall("./" + X + "sheets/" + X + "sheet")
        require(0 < len(sheets) <= 64)
        rels = ET.fromstring(self.parts["xl/_rels/workbook.xml.rels"])
        targets = {n.get("Id"): n.get("Target") for n in rels}
        shared = []
        shared_refs = Counter()
        shared_cells = {}
        strings_path = "xl/sharedStrings.xml"
        if strings_path in self.parts:
            if self.limits:
                items = regions(self.parts[strings_path], X + "sst", [(X + "si",)])
            else:
                strings, positions = parse(self.parts[strings_path])
                require(strings.tag == X + "sst")
                items = ((n, positions) for n in strings.findall(X + "si"))
            for n, positions in items:
                require(len(shared) < MAX_FIELDS, "document_limit")
                node = n.find(X + "t")
                locator = (
                    (strings_path, *positions[node][1:3])
                    if len(n) == 1 and node in positions
                    else None
                )
                shared.append(("".join(t.text or "" for t in n.iter(X + "t")), locator))
        seen = set()
        for index, sheet in enumerate(sheets, 1):
            link = sheet.get(
                "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}id"
            )
            target = targets[link]
            path = target[1:] if target.startswith("/") else "xl/" + target
            require(
                re.fullmatch(r"xl/worksheets/sheet[0-9]+\.xml", path)
                and path not in seen
            )
            seen.add(path)
            rows = self.selected if self.sheet in (None, index) else range(0)
            hidden = sheet.get("state", "visible") != "visible"
            rows_hidden = False
            hidden_columns = []
            if self.limits:
                records = regions(
                    self.parts[path],
                    X + "worksheet",
                    [
                        (X + "sheetFormatPr",),
                        (X + "cols", X + "col"),
                        (X + "sheetData", X + "row"),
                    ],
                )
            else:
                root, offset = parse(self.parts[path], rows, self.caches[path])
                require(root.tag == X + "worksheet")
                records = (
                    (n, offset)
                    for query in [
                        X + "sheetFormatPr",
                        X + "cols/" + X + "col",
                        X + "sheetData/" + X + "row",
                    ]
                    for n in root.findall(query)
                )
            started = False
            for row, offset in records:
                if row.tag == X + "sheetFormatPr":
                    require(not started)
                    rows_hidden |= row.get("zeroHeight", "0") not in ("0", "false")
                    continue
                if row.tag == X + "col":
                    require(not started)
                    if (
                        row.get("hidden", "0") not in ("0", "false")
                        or float(row.get("width", "1")) == 0
                    ):
                        hidden_columns.append(
                            (int(row.get("min")), int(row.get("max")))
                        )
                        require(len(hidden_columns) <= 16384, "document_limit")
                    continue
                started = True
                selected = rows is None or int(row.get("r")) in rows
                for cell in row.findall(X + "c"):
                    addr = cell.get("r", "")
                    m = re.fullmatch(r"([A-Z]{1,3})([1-9][0-9]{0,6})", addr)
                    require(m)
                    if rows is not None:
                        require(row.get("r") == m[2])
                    v = cell.find(X + "v")
                    kind = cell.get("t", "n")
                    if kind == "s":
                        require(v is not None and v.text and v.text.isdecimal())
                        string_id = int(v.text)
                        require(string_id < len(shared))
                        # Count hidden references too. Editing one shared value must never
                        # modify another cell implicitly.
                        shared_refs[string_id] += 1
                    if cell.find(X + "f") is not None:
                        self.complex = True
                        if v in offset:
                            a, _, _, b = offset[v]
                            self.caches[path].append((a, b, b""))
                        continue
                    if not selected:
                        continue
                    column = 0
                    for ch in m[1]:
                        column = 26 * column + ord(ch) - 64
                    if (
                        hidden
                        or row.get("hidden", "1" if rows_hidden else "0")
                        not in ("0", "false")
                        or float(row.get("ht", "1")) == 0
                        or any(lo <= column <= hi for lo, hi in hidden_columns)
                    ):
                        self.complex = True
                        continue
                    key = f"S{index}:{addr}"
                    if kind == "s":
                        self.add(key, shared[string_id][0])
                        shared_cells[key] = string_id
                        self.complex = True
                    elif kind == "inlineStr":
                        nodes = list(cell.iter(X + "t"))
                        locator = (
                            (path, *offset[nodes[0]][1:3])
                            if len(nodes) == 1 and nodes[0] in offset
                            else None
                        )
                        self.add(key, "".join(n.text or "" for n in nodes), locator)
                        self.complex |= locator is None
                    elif kind in ("b", "d", "e") and v is not None and v.text:
                        self.complex = True
                        self.add(key, v.text)
                    elif v is not None and v.text and kind in ("str", "n"):
                        if kind == "n":
                            require(safe_number(v.text))
                            self.numeric.add(key)
                        self.add(key, v.text, (path, *offset[v][1:3]))

        for key, index in shared_cells.items():
            locator = shared[index][1]
            if self.selected is None and locator and shared_refs[index] == 1:
                self.writable[key] = locator

    def validate(self, edits):
        for key, value in edits.items():
            require(
                key in self.writable
                and type(value) is str
                and 0 < len(value.encode()) <= 4096,
                "invalid_document_edit",
            )
            require(
                not any(ord(c) < 32 or c in "\ufffe\uffff" for c in value),
                "invalid_document_edit",
            )
            if key in self.numeric:
                require(safe_number(value), "invalid_document_edit")
            elif self.fmt in ("csv", "tsv", "xlsx"):
                require(
                    not value.lstrip().startswith(("=", "+", "-", "@"))
                    or safe_number(value),
                    "invalid_document_edit",
                )

    def apply(self, edits):
        if not edits:
            return self.blob
        self.validate(edits)
        if self.fmt in ("txt", "md"):
            for key, value in edits.items():
                i = self.writable[key]
                self.rows[i] = value + self.rows[i][len(self.fields[key]) :]
            out = "".join(self.rows)
        elif self.fmt in ("csv", "tsv"):
            chunks = []
            cursor = 0
            for key in sorted(edits, key=self.writable.__getitem__):
                start, end, quoted = self.writable[key]
                value = edits[key]
                if (
                    quoted
                    or self.delimiter in value
                    or '"' in value
                    or ";" in value
                    or "," in value
                ):
                    value = '"' + value.replace('"', '""') + '"'
                chunks.extend((self.text[cursor:start], value))
                cursor = end
            chunks.append(self.text[cursor:])
            out = "".join(chunks)
        else:
            changes = self.caches
            for key, value in edits.items():
                path, i, j = self.writable[key]
                changes[path].append((i, j, escape(value).encode()))
            for path, patches in changes.items():
                if not patches:
                    continue
                raw = memoryview(self.parts[path])
                cursor = 0
                buf = bytearray()
                for i, j, replacement in sorted(patches):
                    require(i >= cursor)
                    buf.extend(raw[cursor:i])
                    buf.extend(replacement)
                    cursor = j
                buf.extend(raw[cursor:])
                self.parts[path] = buf
            self.caches.clear()
            return pack(self.parts)
        return (
            b"\xef\xbb\xbf" if self.blob.startswith(b"\xef\xbb\xbf") else b""
        ) + out.encode()
