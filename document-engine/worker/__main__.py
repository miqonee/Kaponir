"""Protocol v1. One child, three bounded frames, no server credentials."""

import json
import sys

from isolation import restrict
from policy import Rejected, decode, load, require
from session import Session

MAX_FRAME = 6 * 1024 * 1024
PROTOCOL = 2


def read():
    line = sys.stdin.buffer.readline(MAX_FRAME + 1)
    require(line.endswith(b"\n") and len(line) <= MAX_FRAME, "document_limit")
    return decode(line)


def send(payload):
    print(json.dumps(payload, ensure_ascii=False, separators=(",", ":")), flush=True)


def run():
    if sys.platform.startswith("linux"):
        import resource

        for name, maximum in [
            (resource.RLIMIT_AS, 256 * 1024 * 1024),
            (resource.RLIMIT_CPU, 16),
            (resource.RLIMIT_CORE, 0),
            (resource.RLIMIT_FSIZE, 0),
        ]:
            _, hard = resource.getrlimit(name)
            cap = maximum if hard == resource.RLIM_INFINITY else min(hard, maximum)
            resource.setrlimit(name, (cap, cap))
    config = load(sys.argv[1])
    restrict()
    if sys.argv[2:] == ["--check"]:
        send({"version": 1, "protocol": PROTOCOL, "bindings": len(config)})
        return
    first = read()
    require(first["version"] == PROTOCOL, "document_worker_incompatible")
    session = Session(config, first["file"], first.get("range"))
    del first
    send(
        {
            "version": PROTOCOL,
            "projection": session.doc.projection(),
            "range": session.selection,
        }
    )
    send(session.prepare(read()))
    send(session.finish(read()))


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
