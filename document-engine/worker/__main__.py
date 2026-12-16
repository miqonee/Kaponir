"""Protocol v2. One child, bounded frames, no server credentials."""

import json
import sys
from types import SimpleNamespace

from isolation import restrict
from native import make
from policy import Rejected, decode, load, require
from session import Session, attachment

MAX_FRAME = 6 * 1024 * 1024
PROTOCOL = 2


def read():
    line = sys.stdin.buffer.readline(MAX_FRAME + 1)
    require(line.endswith(b"\n") and len(line) <= MAX_FRAME, "document_limit")
    return decode(line)


def send(payload):
    print(json.dumps(payload, ensure_ascii=False, separators=(",", ":")), flush=True)


def run():
    large = sys.argv[2:] == ["--chunks"]
    if sys.platform.startswith("linux"):
        import resource

        for name, maximum in [
            (resource.RLIMIT_AS, (1536 if large else 256) * 1024 * 1024),
            (resource.RLIMIT_CPU, 120 if large else 16),
            (resource.RLIMIT_CORE, 0),
            (resource.RLIMIT_FSIZE, 0),
        ]:
            _, hard = resource.getrlimit(name)
            cap = maximum if hard == resource.RLIM_INFINITY else min(hard, maximum)
            resource.setrlimit(name, (cap, cap))
    config = None if sys.argv[1] == "-" else load(sys.argv[1])
    restrict()
    if sys.argv[2:] == ["--check"]:
        send({"version": 1, "protocol": PROTOCOL, "bindings": len(config)})
        return
    first = read()
    require(first["version"] == PROTOCOL, "document_worker_incompatible")
    managed = first.get("managed") is True
    probe = first.get("probe")
    require(config is not None or managed)
    if probe:
        fmt = probe["format"]
        if fmt in ("docx", "xlsx"):
            key = "P1" if fmt == "docx" else "S1:A1"
            blob = make(SimpleNamespace(fmt=fmt, numeric=set()), {key: "draft"})
        else:
            key = "R1C1" if fmt in ("csv", "tsv") else "L1"
            blob = {"csv": b"draft,keep\n", "tsv": b"draft\tkeep\n"}.get(
                fmt, b"draft\n"
            )
        first["file"] = attachment(fmt, blob)
    limits = first.get("limits")
    require(
        large == (limits is not None) and (not large or managed),
        "document_worker_incompatible",
    )
    if large:
        size = first["attachment_bytes"]
        require(
            type(size) is int and 0 < size <= (100 << 20) * 4 // 3 + 256,
            "document_limit",
        )
        first["file"]["file_data"] = sys.stdin.buffer.read(size).decode("ascii")
        require(len(first["file"]["file_data"]) == size)
    session = Session(config, first["file"], first.get("range"), limits)
    del first
    send(
        {
            "version": PROTOCOL,
            "managed": managed,
            "projection": session.projection(),
            "parts": len(session.groups),
            "range": session.selection,
        }
    )
    for _ in range(len(session.groups)):
        target = read()
        if managed:
            # Only the authenticated proxy supplies this frame. A mounted operator
            # policy remains an upper bound, even for a synthetic check.
            route = tuple(
                target[k] for k in ("scope", "endpoint", "connection", "model")
            ) + (session.doc.fmt,)
            rule = target["managed"]
            if config is not None:
                require(route in config, "document_route_denied")
                ceiling = config[route]
                for field in ("allow", "verified"):
                    rule[field] = [
                        mode for mode in rule[field] if mode in ceiling[field]
                    ]
                rule["native_max_bytes"] = min(
                    rule["native_max_bytes"], ceiling["native_max_bytes"]
                )
            session.config = {route: rule}
        send(session.prepare(target))
        result = session.finish(read())
        if "projection" in result:
            send(result)
    if probe:
        expected = {} if probe["unchanged"] else {key: "approved"}
        require(session.applied == expected, "invalid_document_reply")
    if large:
        data = result["file"].pop("file_data")
        result["attachment_bytes"] = len(data)
        send(result)
        for start in range(0, len(data), 65536):
            sys.stdout.buffer.write(data[start : start + 65536].encode("ascii"))
        sys.stdout.buffer.flush()
    else:
        send(result)


if __name__ == "__main__":
    try:
        run()
    except Rejected as exc:
        send({"error": exc.code})
        sys.exit(1)
    except MemoryError:
        send({"error": "document_limit"})
        sys.exit(1)
    except Exception:  # noqa: BLE001 - close the protocol boundary on any parser failure
        # No parser details or sample text on either pipe.
        send({"error": "invalid_document"})
        sys.exit(1)
