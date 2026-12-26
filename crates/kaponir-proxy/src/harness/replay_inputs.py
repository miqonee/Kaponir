"""Reconstruct the embedded calls of the v126.3 synthetic audit, offline."""
from collections import defaultdict
import json
from pathlib import Path
import sys


def transcript(events, enterprise):
    result, labels = [], {}
    for role, value in events:
        if "#" in role:
            kind, key = role.split("#", 1)
            role = f"{kind}#t{labels.setdefault(key, len(labels) + 1)}"
        result.append([role, value])
        if enterprise and role.startswith("tool_call#"):
            result.append([role, "read"])
    return result


def key(hit):
    return "/".join(str(hit[k]) for k in ("e", "a", "b", "k"))


def calls(packets):
    """Transport retries repeat a request before the next harness step."""
    previous = None
    for p in packets:
        if previous is not None and previous != p["body"]:
            raise ValueError("Retry changed the request")
        if p["finish"] not in ("stop", "length"):
            if previous is not None:
                raise ValueError("Unresolved delivery")
            previous = p["body"]
            continue
        previous = None
        choice = {"finish_reason": p["finish"], "message": {"content": p["reply"]}}
        yield {"body": p["body"], "response": {"choices": [choice]}}
    if previous is not None:
        raise ValueError("Incomplete transport history")


base = Path(sys.argv[1])
sessions = json.loads((base / "inputs/events.json").read_text(encoding="utf-8"))
jobs = defaultdict(list)
with (base / "runs/audit.jsonl").open(encoding="utf-8") as log:
    for line in log:
        event = json.loads(line)
        jobs[event["key"]].append(event)
expected = {f"{ed}-{model}-{mode}-{i:03d}" for ed in ("ce", "ee")
            for model in ("terra", "ds") for mode in ("full", "protected")
            for i in range(len(sessions))}
if expected != jobs.keys():
    raise ValueError("Audit job set differs from the planned matrix")
with (base / "runs/mirror.jsonl").open(encoding="utf-8") as log:
    for line in log:
        row = json.loads(line)
        name = row["key"]
        ed, _, mode, index = name.split("-")
        source = transcript(sessions[int(index)]["events"], ed == "ee")
        print(json.dumps(dict(id=name, events=source, mode=mode, cuts=row["cuts"],
                              steps=list(calls(jobs.pop(name))), masks=sorted(map(key, row["masks"])),
                              review=sorted(map(key, row["review"])), incomplete=row["incomplete"]),
                         ensure_ascii=False))
if jobs:
    raise ValueError("Missing audit outcomes")
