"""Write the frozen 800-task audit stream to stdout. Only use the synthetic audit release."""
import json
from pathlib import Path
import sys

base = Path(sys.argv[1])
sessions = {row["id"]: row for row in json.loads((base / "inputs/sessions.json").read_text())}
jobs = {}
started, completed = set(), set()
with (base / "runs/online.jsonl").open(encoding="utf-8") as log:
    for line in log:
        event = json.loads(line)
        if "key" not in event:
            continue
        session, provider, mode = event["key"].split("/")
        if mode not in ("full", "protected"):
            continue
        job = event["job"]
        if event["type"] == "task":
            started.add(event["key"])
            jobs[job] = []
        elif event["type"] == "call" and not event["retry"]:
            jobs[job].append({"body": event["body"]})
        elif event["type"] == "result":
            jobs[job][-1]["response"] = event["reply"]
        elif event["type"] == "done":
            data = event["data"]
            row = dict(id=session, events=sessions[session]["events"], cuts=sessions[session]["cuts"],
                       steps=jobs.pop(job), mode=mode, masks=data["confirmed"], incomplete=bool(data["incomplete"]))
            print(json.dumps(row, ensure_ascii=False))
            if event["key"] in completed:
                raise ValueError("Duplicate completed task")
            completed.add(event["key"])
# The audit journal also contains four interrupted attempts. A complete
# replacement for each of those task keys must be present.
if len(completed) != 800 or completed != started:
    raise ValueError("Incomplete audit archive")
