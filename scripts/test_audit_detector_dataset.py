import json
import unittest

from audit_detector_dataset import audit, DatasetError


def row(identifier, actions, text="🧾 x x yz"):
    encoded = text.encode()
    spans = [
        {"start_byte": encoded.index(value.encode(), start),
         "end_byte": encoded.index(value.encode(), start) + len(value.encode()),
         "action": action, "kind": "CUSTOM"}
        for value, start, action in actions
    ]
    return {"id": identifier, "text": text, "spans": spans, "group": "test"}


class TestDetectorDatasetAudit(unittest.TestCase):
    def test_contextual_conflict_is_not_a_conflict_at_one_position(self):
        sample = row("one", [("x", 0, "keep"), ("x", 6, "mask"), ("yz", 0, "review")])
        empty = row("two", [], "clean example")
        summary, keys = audit(map(json.dumps, [sample, empty]))
        self.assertEqual(summary["examples_with_repeated_value"], 1)
        self.assertEqual(summary["examples_with_multiple_distinct_values"], 1)
        self.assertEqual(summary["examples_without_spans"], 1)
        self.assertEqual(summary["same_value_with_mask_and_keep"], 1)
        self.assertEqual(summary["same_source_span_with_conflicting_labels"], 0)
        self.assertEqual(summary["spans_by_action"], {"keep": 1, "mask": 1, "review": 1})
        self.assertNotIn("🧾", json.dumps(summary, ensure_ascii=False))
        self.assertEqual(len(keys[1]), 1)

    def test_duplicate_and_actual_conflict(self):
        rows = [row("one", [("x", 0, "mask")]), row("two", [("x", 0, "mask")]),
                row("three", [("x", 0, "keep")])]
        summary, _ = audit(map(json.dumps, rows))
        self.assertEqual(summary["duplicate_example_annotations"], 1)
        self.assertEqual(summary["same_source_span_with_conflicting_labels"], 1)

    def test_invalid_utf8_and_draft_are_not_usable(self):
        example = row("one", [("x", 0, "mask")])
        example["spans"][0]["start_byte"] = 1
        with self.assertRaisesRegex(DatasetError, "UTF-8 boundary"):
            audit([json.dumps(example)])
        example["status"] = "draft"
        with self.assertRaisesRegex(DatasetError, "not grouped drafts"):
            audit([json.dumps(example)])


if __name__ == "__main__":
    unittest.main()
