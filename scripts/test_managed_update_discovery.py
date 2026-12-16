"""The live Compose gate must fail closed and never disclose updater errors."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import runpy
import unittest
from unittest.mock import Mock

fixture = runpy.run_path(str(Path(__file__).resolve().parents[1] / "tests/community_managed_compose_test.py"))
startup_offer = fixture["startup_offer"]
READY = dict(installed="1.0.5", official=True, enabled=True, checking=False, agent_connected=True,
             can_install=True, reason="ready", latest="1.1.0", last_check=10, last_success=10, error=None)


class StartupOfferTest(unittest.TestCase):
    def setUp(self):
        self.out = io.StringIO()
        self.sidebar = Mock()
        self.sidebar.inner_text.return_value = "Обновить до v1.1.0"
        self.expect = Mock()

    def check(self, *states):
        with redirect_stdout(self.out):
            return startup_offer(self.sidebar, Mock(side_effect=states), self.expect)

    def test_exact_target_after_automatic_check(self):
        self.assertEqual(self.check(dict(READY, checking=True), READY), "1.1.0")
        self.expect.return_value.to_contain_text.assert_called_once_with("Обновить до v", timeout=90000)

    def test_no_manual_retry_or_sensitive_details(self):
        for error, kind in (("GitHub update request failed (HTTP 403)", "HTTP 403"),
                            ("error sending request: dns error", "dns"),
                            ("cannot verify GitHub release attestation", "attestation")):
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "automatic"):
                self.check(dict(READY, reason="check_failed", can_install=False,
                                latest="secret", error=error + " https://secret", operation={"detail": "secret"}))
            self.assertIn('"error": "' + kind + '"', self.out.getvalue())
        self.assertNotIn("secret", self.out.getvalue())
        self.expect.assert_not_called()
        self.sidebar.click.assert_not_called()

    def test_cached_wrong_or_disconnected_offer_cannot_pass(self):
        for change in (dict(reason="check_failed"), dict(agent_connected=False), dict(error="secret"),
                       dict(latest="1.0.5"), dict(latest="1.1.1"), dict(latest="1.1.0-rc")):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.check(READY, dict(READY, **change))
        self.assertNotIn("secret", self.out.getvalue())

    def test_no_status_does_not_mask_original_ui_failure(self):
        self.expect.return_value.to_contain_text.side_effect = AssertionError("no offer")
        with self.assertRaisesRegex(AssertionError, "no offer"):
            self.check(READY, OSError("secret"))
        self.assertIn("unavailable", self.out.getvalue())
        self.assertNotIn("secret", self.out.getvalue())


if __name__ == "__main__":
    unittest.main()
