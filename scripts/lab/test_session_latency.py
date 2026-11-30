"""Offline checks for the benchmark firewall preflight. No fixture process is launched."""

from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from session_latency import SIGNAL_LISTEN, firewall_preflight


class MediaPreflight(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.checker = Path(self.temp.name) / "verified" / "desk-media.exe"
        self.media = Path(self.temp.name) / "old" / "desk-media.exe"
        for path in (self.checker, self.media):
            path.parent.mkdir()
            path.touch()
        (self.checker.parent / "runtime/bin").mkdir(parents=True)

    def test_accepts_verified_application_rule_and_never_executes_legacy_target(self):
        reply = '{"type":"firewall_check","permit":true,"message":"inbound applications rules cover this path"}'
        with patch("session_latency.subprocess.run", return_value=subprocess.CompletedProcess([], 0, stdout=reply)) as run:
            report = firewall_preflight(self.checker, self.media)
        self.assertEqual(run.call_args.args[0], [str(self.checker), "firewall-check", str(self.media)])
        self.assertFalse(run.call_args.kwargs["shell"])
        self.assertEqual(run.call_args.kwargs["cwd"], self.checker.parent)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(SIGNAL_LISTEN, "127.0.0.1:0")
        self.assertTrue(report["verdict"]["permit"])

    def test_unknown_old_or_denied_checker_stops_before_any_fixture(self):
        for rc, text in ((0, '{}'), (0, 'invalid'), (2, '{"type":"firewall_check","permit":false}'),
                         (3, '{"type":"firewall_check","permit":true}')):
            with self.subTest(rc=rc, text=text), patch("session_latency.subprocess.run",
                    return_value=subprocess.CompletedProcess([], rc, stdout=text)) as run:
                with self.assertRaises(RuntimeError):
                    firewall_preflight(self.checker, self.media)
                self.assertEqual(run.call_count, 1)


if __name__ == "__main__":
    unittest.main()
