import hashlib
from contextlib import nullcontext, redirect_stderr, redirect_stdout
from http.server import ThreadingHTTPServer
from io import StringIO
import json
from pathlib import Path
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from benchmark_community_scaling import (
    LOOPBACK, PROXY, Fixture, Load, Mock, annotate_overlap, call, grouped, main,
    mask_cache, operation, parse_args, percentiles, phase_order, pinned_binary,
    separated_ints, traffic_relation, valid_browser_rows, window_samples,
)


def span(start, end):
    return {"start_ms": start, "end_ms": end}


class BenchmarkCommunityScalingTests(unittest.TestCase):
    def test_main_writes_a_completed_small_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "kaponir"
            binary.write_text("#!/bin/sh\nprintf 'synthetic version\\n'\n")
            output = Path(tmp) / "report.json"
            argv = ["benchmark_community_scaling", "--binary", str(binary), "--no-browser",
                    "--sizes", "", "--empty-history", "1", "--load", "off", "--output", str(output)]
            with patch.object(sys, "argv", argv), redirect_stdout(StringIO()), redirect_stderr(StringIO()), \
                    patch("benchmark_community_scaling.environment", return_value=nullcontext((1, 1))), \
                    patch.object(Fixture, "prepare") as prepare, \
                    patch("benchmark_community_scaling.report_case", return_value={}):
                main()
            prepare.assert_called_once_with(0, 1)
            result = json.loads(output.read_text())
            self.assertEqual(result["status"], "completed")
            self.assertTrue(result["config"]["platform"])
            self.assertEqual(result["config"]["binary"]["version"], "synthetic version")
            self.assertEqual(result["cases"][0]["fixture"], "empty-pending-1")

    def test_p95_is_omitted_for_short_samples(self):
        self.assertEqual(percentiles([]), {"n": 0, "p50_ms": None, "p95_ms": None})
        self.assertEqual(percentiles([1, 2, 3, 4]), {"n": 4, "p50_ms": 2.5, "p95_ms": None})
        self.assertIsNone(percentiles(list(range(39)))["p95_ms"])
        self.assertEqual(percentiles(list(range(40)))["p95_ms"], 37)
        self.assertEqual(percentiles(list(range(200)))["p95_ms"], 189)
        self.assertEqual(separated_ints("250,500,250,1000"), [250, 500, 1000])

    def test_groups_snapshot_and_effective_limit_not_raw_ids(self):
        args = {"status": "history", "stable": "true", "limit": "500", "sort": "recent"}
        reply = {"snapshot": "private-fixture-id", "limit": 250, "items": [1, 2], "offset": 0, "total": 4200}
        create = operation(args, reply)
        reuse = operation(args | {"snapshot": "private-fixture-id"}, reply)
        live = operation(args | {"stable": "false"}, reply | {"snapshot": None})
        self.assertEqual((create["request_snapshot"], create["response_snapshot"]), ("fresh", "created"))
        self.assertEqual((reuse["request_snapshot"], reuse["response_snapshot"]), ("reuse", "reused"))
        self.assertEqual((live["request_snapshot"], live["response_snapshot"]), ("live", "absent"))
        self.assertEqual((create["requested_limit"], create["effective_limit"]), (500, 250))
        self.assertNotIn("private-fixture-id", json.dumps([create, reuse, live]))
        stats = grouped([{"operation": op, "traffic_relation": relation, "latency": value}
            for op, relation, value in [(create, "inside_traffic_window", 10),
            (reuse, "inside_traffic_window", 3), (reuse, "after_traffic_window", 2)]], ("latency",))
        self.assertEqual([row["latency"]["p50_ms"] for row in stats], [10, 3, 2])

    def test_browser_window_may_render_fewer_rows_only_with_navigation(self):
        for rows, api, nav, ok in [(0, 0, False, True), (100, 250, True, True),
                (100, 250, False, False), (0, 250, True, False), (51, 50, True, False)]:
            self.assertEqual(valid_browser_rows({"rows": rows, "window_navigation": nav}, api), ok)

    def test_virtual_row_count_requires_a_round_trip_scroll(self):
        partial = {"rows": 24, "window_navigation": False, "virtual": True}
        self.assertFalse(valid_browser_rows(partial, 1000))
        self.assertTrue(valid_browser_rows(dict(partial, scroll_verified=True), 1000))
        self.assertFalse(valid_browser_rows(dict(partial, rows=0, scroll_verified=True), 1000))

    def test_samples_outside_and_straddling_window_are_excluded(self):
        review = [span(4, 7), span(5, 8)]
        entries = [span(l, r) | {"body_ms": r - l} for l, r in [(0, 4), (2, 3), (3, 9), (8, 10), (9, 11)]]
        record = window_samples(entries, (2, 10), review)
        self.assertEqual(record["excluded_outside_window"], 2)
        self.assertEqual([s["overlap_journal_ms"] for s in record["samples"]], [0, 4, 0])
        self.assertEqual(record["overlapping_journal"]["n"], 1)
        self.assertEqual(record["outside_journal"]["n"], 2)
        self.assertEqual(traffic_relation(9, 11, (2, 10)), "crosses_traffic_boundary")
        self.assertEqual(traffic_relation(10, 11, (2, 10)), "after_traffic_window")

    def test_only_two_of_36_scheduled_reviews_actually_overlap(self):
        journal = [span(i, i + 4) | {"kind": "api_sample"} for i in range(10, 370, 10)]
        journal.append(span(0, 1) | {"kind": "api_snapshot_setup"})
        traffic = {"traffic_window": span(0, 1000), "proxy": {"samples": [span(0, 12)]},
                   "jobs_poll": {"samples": [span(19, 21)]}}
        result = annotate_overlap("proxy_jobs_with_review", [], journal, traffic)
        self.assertEqual(result["scheduled_review_samples_inside"], 36)
        self.assertEqual(result["overlapping_review_samples_inside"], 2)
        self.assertEqual(result["overlapping_review_samples_by_stream"], {"proxy": 1, "jobs_poll": 1})
        self.assertTrue(result["eligible"])

    def test_each_stream_uses_its_own_actual_overlap(self):
        journals = [span(1, 3) | {"kind": "api_snapshot_setup"}, span(100, 110) | {"kind": "api_sample"}]
        for stream, other in (("proxy", "jobs_poll"), ("jobs_poll", "proxy")):
            with self.subTest(stream=stream):
                traffic = {"traffic_window": span(0, 1000), stream: {"samples": [span(95, 105)]},
                           other: {"samples": [span(0, 4)]}}
                result = annotate_overlap("proxy_jobs_with_review", [], journals, traffic)
                self.assertFalse(result["eligible"])
                self.assertTrue(result["by_stream"][stream]["eligible"])
                self.assertFalse(result["by_stream"][other]["eligible"])
                self.assertEqual(result["by_stream"][other]["overlapping_measured_review_samples"], 0)
                self.assertTrue(annotate_overlap("proxy_jobs_only", [], [], traffic)["eligible"])

    def test_nominal_phase_can_have_no_valid_timing_or_no_overlap(self):
        empty = {"traffic_window": span(0, 0.001), "proxy": {"samples": []}, "jobs_poll": {"samples": []}}
        self.assertFalse(annotate_overlap("proxy_jobs_only", [], [], empty)["eligible"])
        different = {"traffic_window": span(0, 1000), "proxy": {"samples": [span(1, 4)]},
                     "jobs_poll": {"samples": [span(5, 6)]}}
        result = annotate_overlap("proxy_jobs_with_review", [], [span(100, 110) | {"kind": "api_sample"}], different)
        self.assertFalse(result["eligible"])
        self.assertEqual(result["overlapping_review_samples_inside"], 0)
        self.assertTrue(all(not s["eligible"] for s in result["by_stream"].values()))

    def test_balanced_phase_order_includes_both_control_orders(self):
        phases = ["review_only", "proxy_jobs_only", "proxy_jobs_with_review",
                  "proxy_jobs_with_review", "proxy_jobs_only"]
        self.assertEqual(phase_order(True, "balanced"), phases)
        self.assertEqual(phase_order(False, "balanced"), phases[:1])
        self.assertEqual(phase_order(True, "concurrent-first"), phases[:1] + phases[3:])

    def test_intervals_are_finite_and_valid(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = Path(tmp) / "kaponir"
            dummy.touch()
            for param, value in [("--traffic-seconds", "0"), ("--jobs-interval", "nan"),
                                 ("--proxy-interval", "inf"), ("--jobs-interval", "-1"),
                                 ("--traffic-seconds", "1e99")]:
                with self.subTest(param=param, value=value), redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                    parse_args(["--binary", str(dummy), f"{param}={value}"])
            self.assertEqual(parse_args(["--binary", str(dummy), "--proxy-interval=0"]).proxy_interval, 0)

    def test_pinned_binary_fingerprint_survives_input_replacement(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "test"
            data = b"#!/bin/sh\nprintf 'synthetic version\\n'\n"
            binary.write_bytes(data)
            with pinned_binary(binary, "declared") as (local, receipt):
                binary.write_bytes(b"different")
                self.assertEqual(local.read_bytes(), data)
                self.assertEqual(receipt, {"sha256": hashlib.sha256(data).hexdigest(),
                                           "version": "synthetic version", "declared_revision": "declared"})
            self.assertFalse(local.exists())

    def test_background_jobs_exception_fails_the_phase(self):
        args = SimpleNamespace(proxy_interval=.03, jobs_interval=.03, traffic_seconds=.5, context_bytes=100)
        mock = SimpleNamespace(lock=threading.Lock(), mock_calls=0)
        worker = Load(args, 1, mock, [])

        def local_proxy():
            with mock.lock:
                mock.mock_calls += 1
            return {}, span(0, 1) | {"body_ms": 1}

        with patch.object(worker, "proxy", side_effect=local_proxy), \
                patch("benchmark_community_scaling.mask_cache", return_value=None), \
                patch("benchmark_community_scaling.call", side_effect=KeyError("fixture scheduler")):
            with self.assertRaisesRegex(RuntimeError, r"background benchmark failed: jobs_poll \(KeyError\)"):
                with worker:
                    worker.wait()
        self.assertFalse(hasattr(worker, "result"))
        self.assertTrue(all(not thread.is_alive() for thread in worker.workers))

    def test_fixture_checks_instead_of_assuming_uniqueness(self):
        fixture = Fixture(1)
        with patch.object(fixture, "seed") as seed, patch.object(fixture, "total", side_effect=[25, 498, 500]):
            self.assertEqual(fixture.fill(500, "sample"), 500)
        self.assertEqual([entry.args for entry in seed.call_args_list], [(475, "sample"), (2, "sample")])

    def test_fixture_seeds_batched_committed_distinct_synthetic_paths(self):
        with patch("benchmark_community_scaling.call") as request:
            fixture = Fixture(1)
            fixture.seed(30, "sample")
            fixture.seed(1, "sample")
        bodies = [entry.args[2] for entry in request.call_args_list]
        self.assertTrue(all(row["commit"] is True for row in bodies))
        groups = [row["text"].splitlines() for row in bodies]
        self.assertEqual([len(rows) for rows in groups], [25, 5, 1])
        self.assertEqual(len({row for rows in groups for row in rows}), 31)

    def test_legacy_cache_counts_remain_unknown(self):
        counts = {"hits": 1, "misses": 2, "bypassed": 0, "measured_requests": 2}
        def metrics(cache):
            return {"traffic": {"total": {"usage": {"mask_cache": cache}}}}, {}
        with patch("benchmark_community_scaling.call", side_effect=[
                ({}, {}), metrics(counts | {"hits": False}), metrics(counts | {"extra": "omitted"}),
                ({"traffic": {"total": {"requests": 0}}}, {}),
                ({"traffic": {"total": {"requests": 1}}}, {})]):
            self.assertIsNone(mask_cache(1))
            self.assertIsNone(mask_cache(1))
            self.assertEqual(mask_cache(1), counts)
            self.assertEqual(mask_cache(1, zero_if_empty=True), dict.fromkeys(counts, 0))
            self.assertIsNone(mask_cache(1, zero_if_empty=True))

    def test_mock_accepts_only_synthetic_model(self):
        with ThreadingHTTPServer((LOOPBACK, 0), Mock) as mock:
            mock.lock, mock.mock_calls = threading.Lock(), 0
            thread = threading.Thread(target=mock.serve_forever, daemon=True)
            thread.start()
            try:
                with self.assertRaisesRegex(RuntimeError, "HTTP 400"):
                    call(mock.server_port, PROXY, {"model": "not-the-fixture"})
                body, timing = call(mock.server_port, PROXY, {"model": "fixture-model"})
                self.assertEqual(body["choices"][0]["message"]["content"], "Synthetic reply.")
                self.assertEqual(mock.mock_calls, 1)
                self.assertGreater(timing["bytes"], 0)
            finally:
                mock.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
