"""Build clean, minimal Office packages solely from masked values.

Never copy provider ZIP members back into the user's document.
"""

import csv
import io
from collections import defaultdict

from formats import SHEET, WORD, escape, pack, safe_number

TYPES = "http://schemas.openxmlformats.org/package/2006/content-types"
REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
PKG = "http://schemas.openxmlformats.org/package/2006/relationships"
OFFICE = "application/vnd.openxmlformats-officedocument."
MIME = {
    "docx": OFFICE + "wordprocessingml.document",
    "xlsx": OFFICE + "spreadsheetml.sheet",
    "txt": "text/plain",
    "md": "text/markdown",
    "csv": "text/csv",
    "tsv": "text/tab-separated-values",
}


def make(doc, values):
    fmt = doc.fmt
    if fmt in ("txt", "md"):
        return "\n".join(
            values.get(f"L{i}", "") for i in range(1, len(doc.rows) + 1)
        ).encode()
    if fmt in ("csv", "tsv"):
        stream = io.StringIO(newline="")
        writer = csv.writer(stream, delimiter=doc.delimiter)
        for i, row in enumerate(doc.rows, 1):
            writer.writerow([values[f"R{i}C{j}"] for j in range(1, len(row) + 1)])
        return stream.getvalue().encode()
    parts = {}
    main = "word/document.xml" if fmt == "docx" else "xl/workbook.xml"
    content = [
        f'<Types xmlns="{TYPES}"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/{main}" ContentType="{MIME[fmt]}.main+xml"/>'
    ]
    parts["_rels/.rels"] = (
        f'<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="{main}"/></Relationships>'
    )
    if fmt == "docx":
        items = [f'<w:document xmlns:w="{WORD}"><w:body>']
        for i in range(1, max(int(k[1:]) for k in values) + 1):
            text = values.get(f"P{i}")
            items.append(
                "<w:p/>"
                if text is None
                else f'<w:p><w:r><w:t xml:space="preserve">{escape(text)}</w:t></w:r></w:p>'
            )
        parts[main] = "".join(items) + "</w:body></w:document>"
    else:
        tabs = defaultdict(lambda: defaultdict(list))
        for key, value in values.items():
            sheet, addr = key.split(":")
            number = int(sheet[1:])
            row = int(addr.lstrip("ABCDEFGHIJKLMNOPQRSTUVWXYZ"))
            if key in doc.numeric and safe_number(value):
                cell = f'<c r="{addr}"><v>{value}</v></c>'
            else:
                cell = f'<c r="{addr}" t="inlineStr"><is><t xml:space="preserve">{escape(value)}</t></is></c>'
            tabs[number][row].append(cell)
        book = [f'<workbook xmlns="{SHEET}" xmlns:r="{REL}"><sheets>']
        rels = [f'<Relationships xmlns="{PKG}">']
        for i in range(1, max(tabs) + 1):
            book.append(f'<sheet name="S{i}" sheetId="{i}" r:id="rId{i}"/>')
            dest = f"worksheets/sheet{i}.xml"
            rels.append(
                f'<Relationship Id="rId{i}" Type="{REL}/worksheet" Target="{dest}"/>'
            )
            content.append(
                f'<Override PartName="/xl/{dest}" ContentType="{OFFICE}spreadsheetml.worksheet+xml"/>'
            )
            rows = "".join(
                f'<row r="{j}">{"".join(row)}</row>' for j, row in tabs[i].items()
            )
            parts["xl/" + dest] = (
                f'<worksheet xmlns="{SHEET}"><sheetData>{rows}</sheetData></worksheet>'
            )
        parts[main] = "".join(book) + "</sheets></workbook>"
        parts["xl/_rels/workbook.xml.rels"] = "".join(rels) + "</Relationships>"
    parts["[Content_Types].xml"] = "".join(content) + "</Types>"
    return pack(parts)
