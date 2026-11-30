#!/usr/bin/env python3
"""Summarize checked Kaponir JSONL exports locally, without emitting values or excerpts."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import sys

ACTIONS = {"mask", "keep", "review"}


class DatasetError(ValueError):
    """Only fixed diagnostics: never include a dataset value in an exception."""


def audit(lines):
    counts = Counter()
    labels = Counter()
    ids = set()
    duplicates = set()
    values = defaultdict(set)
    positions = defaultdict(set)
    documents = set()
    groups = set()
    for line_number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            row = json.loads(line)
            if (not isinstance(row, dict)
                    or row.get("status", "checked") != "checked"
                    or "occurrences" in row):
                raise DatasetError("expected checked training export, not grouped drafts")
            doc_id = row.get("id")
            source = row.get("text")
            spans = row.get("spans")
            if not isinstance(doc_id, str) or not doc_id or doc_id in ids:
                raise DatasetError("missing or duplicate example ID")
            if not isinstance(source, str) or not source or not isinstance(spans, list):
                raise DatasetError("invalid example text or spans")
            ids.add(doc_id)
            source = source.encode("utf-8")
            digest = hashlib.sha256(source).digest()
            documents.add(digest)
            group = row.get("group")
            if isinstance(group, str) and group:
                groups.add(group)
            counts["examples"] += 1
            counts["examples_without_spans"] += not spans

            parsed = []
            for span in spans:
                if not isinstance(span, dict):
                    raise DatasetError("invalid span")
                start, end = span.get("start_byte"), span.get("end_byte")
                action, kind = span.get("action"), span.get("kind")
                if (type(start) is not int or type(end) is not int
                        or not 0 <= start < end <= len(source)
                        or not isinstance(action, str) or action not in ACTIONS
                        or not isinstance(kind, str) or not kind):
                    raise DatasetError("invalid span bounds or label")
                value = source[start:end].decode("utf-8")
                if "value" in span and span["value"] != value:
                    raise DatasetError("span does not match source")
                parsed.append((start, end, action, kind, source[start:end]))
            parsed.sort()
            previous = 0
            doc_values = Counter()
            for start, end, action, kind, value in parsed:
                if start < previous:
                    raise DatasetError("overlapping spans")
                previous = end
                if action != "review":
                    values[value].add(action)
                    positions[(digest, start, end)].add((action, kind))
                labels[action] += 1
                doc_values[value] += 1
            counts["examples_with_repeated_value"] += any(n > 1 for n in doc_values.values())
            counts["examples_with_multiple_distinct_values"] += len(doc_values) > 1
            signature = (digest, tuple((s, e, a, k) for s, e, a, k, _ in parsed))
            counts["duplicate_example_annotations"] += signature in duplicates
            duplicates.add(signature)
        except (json.JSONDecodeError, UnicodeError):
            raise DatasetError(f"line {line_number}: invalid JSON or UTF-8 boundary") from None
        except DatasetError as exc:
            raise DatasetError(f"line {line_number}: {exc}") from None

    return {
        "examples": counts["examples"],
        "examples_without_spans": counts["examples_without_spans"],
        "examples_with_repeated_value": counts["examples_with_repeated_value"],
        "examples_with_multiple_distinct_values": counts["examples_with_multiple_distinct_values"],
        "duplicate_example_annotations": counts["duplicate_example_annotations"],
        "spans_by_action": {key: labels[key] for key in sorted(ACTIONS)},
        "same_value_with_mask_and_keep": sum(len(actions) > 1 for actions in values.values()),
        "same_source_span_with_conflicting_labels": sum(len(entries) > 1 for entries in positions.values()),
    }, (documents, values.keys(), groups)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("training", type=Path)
    cli.add_argument("--validation", type=Path)
    args = cli.parse_args()
    try:
        with args.training.open(encoding="utf-8") as f:
            result, train_keys = audit(f)
        report = {"training": result}
        if args.validation:
            with args.validation.open(encoding="utf-8") as f:
                report["validation"], valid_keys = audit(f)
            report["split_overlap"] = dict(zip(
                ("exact_source_texts", "exact_labeled_values", "group_ids"),
                (len(left & right) for left, right in zip(train_keys, valid_keys)),
            ))
        print(json.dumps(report, indent=2))
    except (DatasetError, OSError, UnicodeError) as exc:
        print(str(exc) if isinstance(exc, DatasetError) else "Cannot read UTF-8 dataset.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
