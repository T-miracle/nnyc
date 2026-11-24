"""Synthetic controls for the GUI report checker. No Windows VM or media is used."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


CHECKER = Path(__file__).with_name("check_session.py")
VM_ID = "00000000-0000-4000-8000-000000000001"


def samples(host, route="lan"):
    return [
        {
            "entry": "gui", "format": 1, "session": "test-only", "host": host,
            "device": "guest" if host else "viewer", "peer": "viewer" if host else "guest",
            "path": route, "at_ms": 1000 * tick, "secure": False, "control_ready": True,
            "host_video": {"encoder": "x264enc", "capture_source": "gdiscreencapsrc",
                           "compatibility": True},
            "frames": 0 if host else 20 * tick, "decoded_frames": 0 if host else 21 * tick,
            "width": 1280, "height": 720, "decoder": None if host else "avdec_h264",
            "audio_buffers": 0 if host else 8 * tick,
        }
        for tick in range(5)
    ]


class CheckerTests(unittest.TestCase):
    def run_checker(self, guest, viewer, route="direct", corrupt_receipt=False):
        with TemporaryDirectory() as temp:
            paths = [Path(temp) / name for name in ("guest.jsonl", "viewer.jsonl")]
            for path, rows in zip(paths, (guest, viewer)):
                path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            digest = hashlib.sha256(paths[0].read_bytes()).hexdigest()
            receipt = {"source": "PowerShell Direct", "vm_name": "DeskStream-Win11-Test",
                       "vm_id": VM_ID, "sha256": "0" * 64 if corrupt_receipt else digest}
            Path(str(paths[0]) + ".hyperv.json").write_text(json.dumps(receipt), encoding="utf-8")
            return subprocess.run([sys.executable, str(CHECKER), *paths, "--route", route,
                                   "--seconds", "4"], capture_output=True, text=True, timeout=10)

    def assert_no_match(self, guest, viewer, route="direct"):
        result = self.run_checker(guest, viewer, route)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("No matching GUI session", result.stderr)

    def test_direct_and_relay_report_measured_viewer_deltas(self):
        for observed, requested in [("lan", "direct"), ("relay", "relay")]:
            with self.subTest(route=requested):
                result = self.run_checker(samples(True, observed), samples(False, observed), requested)
                self.assertEqual(result.returncode, 0, result.stderr)
                report = json.loads(result.stdout)
                self.assertEqual((report["route"], report["guest_vm_id"]), (observed, VM_ID))
                self.assertEqual((report["seconds"], report["rendered_frames"], report["fps"],
                                  report["audio_buffers"]), (4, 80, 20, 32))

    def test_frozen_or_restarted_counter_breaks_the_interval(self):
        for key in ("frames", "decoded_frames"):
            for interruption in ("stall", "reset"):
                with self.subTest(key=key, interruption=interruption):
                    viewer = samples(False)
                    viewer[2][key] = viewer[1][key] if interruption == "stall" else 0
                    self.assert_no_match(samples(True), viewer)

    def test_unrelated_endpoints_paths_and_inactive_intervals_are_rejected(self):
        for key, value in [("session", "other"), ("peer", "other"), ("path", "relay"),
                           ("secure", True), ("control_ready", False)]:
            with self.subTest(key=key):
                viewer = samples(False)
                for row in viewer:
                    row[key] = value
                self.assert_no_match(samples(True), viewer)
        guest = samples(True)
        for row in guest:
            row["at_ms"] += 5000
        self.assert_no_match(guest, samples(False))

    def test_modified_guest_report_fails_receipt_validation(self):
        result = self.run_checker(samples(True), samples(False), corrupt_receipt=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("guest report does not match", result.stderr)


if __name__ == "__main__":
    unittest.main()
