"""Exercise Compose discovery without Docker, Playwright, or a release server."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import Mock


path = Path(__file__).resolve().parents[1] / "tests" / "community_managed_compose_test.py"
spec = importlib.util.spec_from_file_location("compose_sidebar", path)
sidebar = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sidebar)


class OfferTest(unittest.TestCase):
    def setUp(self):
        self.check = Mock()
        self.wait = Mock()
        self.failure = dict(enabled=True, reason="check_failed", error="connection reset")
        self.ready = dict(enabled=True, agent_connected=True, latest="1.2.3", can_install=True)

    def test_only_discovery_retries(self):
        status = Mock(side_effect=[
            dict(enabled=True, checking=True),
            *([self.failure] * 6),
            dict(self.failure, checking=True),
            dict(self.ready, agent_connected=False, reason="agent"),
            self.ready,
        ])
        self.assertEqual(sidebar.wait_for_offer(status, self.check, self.wait), "1.2.3")
        self.check.assert_called_once_with()

    def test_pinned_github_statuses_are_bounded_and_classified(self):
        for code in (403, 408, 429, 500, 502, 503, 504):
            failure = dict(self.failure, error=f"GitHub update request failed (HTTP {code})")
            check = Mock()
            status = Mock(side_effect=[failure] * 6 + [self.ready])
            self.assertEqual(sidebar.wait_for_offer(status, check, self.wait), "1.2.3")
            check.assert_called_once_with()
        state = dict(self.failure, error="GitHub update request failed (HTTP 404)")
        with self.assertRaisesRegex(AssertionError, "HTTP 404"):
            sidebar.wait_for_offer(lambda: state, self.check, self.wait)
        self.check.assert_not_called()

    def test_offer_during_backoff_does_not_trigger_a_check(self):
        status = Mock(side_effect=[self.failure, self.ready])
        self.assertEqual(sidebar.wait_for_offer(status, self.check, self.wait), "1.2.3")
        self.check.assert_not_called()

    def test_never_retry_install_or_failed_verification(self):
        for state in (
            dict(self.failure, error="signature mismatch after timeout"),
            dict(self.failure, error="checksum mismatch"),
            dict(self.ready, reason="check_failed", error="signature mismatch"),
            dict(self.ready, operation={"phase": "installing"}),
            dict(self.ready, operation={"phase": "failed"}),
            dict(self.ready, enabled=False),
        ):
            with self.assertRaises(AssertionError):
                sidebar.wait_for_offer(lambda: state, self.check, self.wait)
        self.check.assert_not_called()

    def test_bounded_retries_and_no_raw_remote_error(self):
        state = dict(self.failure, error="connection reset private fixture")
        with self.assertRaises(AssertionError) as caught:
            sidebar.wait_for_offer(lambda: state, self.check, self.wait)
        self.assertNotIn("private fixture", str(caught.exception))
        self.assertEqual(self.check.call_count, 2)

    def test_stalled_startup_expires_without_duplicate_requests(self):
        with self.assertRaises(AssertionError):
            sidebar.wait_for_offer(lambda: dict(enabled=True, checking=True), self.check, self.wait)
        self.check.assert_not_called()
        self.assertEqual(self.wait.call_count, 60)
