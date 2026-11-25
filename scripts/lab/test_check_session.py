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
DISK_SOURCE = {
    "source": "Hyper-V exchange disk", "read_only": True,
    "run_id": "00000000000040008000000000000002",
    "vhd_id": "00000000-0000-4000-8000-000000000003",
    "disk_guid": "00000000-0000-4000-8000-000000000004",
    "partition_guid": "00000000-0000-4000-8000-000000000005",
}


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
    def run_checker(self, guest, viewer, route="direct", corrupt_receipt=False, collection=None):
        with TemporaryDirectory() as temp:
            paths = [Path(temp) / name for name in ("guest.jsonl", "viewer.jsonl")]
            for path, rows in zip(paths, (guest, viewer)):
                path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            digest = hashlib.sha256(paths[0].read_bytes()).hexdigest()
            receipt = {"source": "PowerShell Direct", "vm_name": "DeskStream-Win11-Test",
                       "vm_id": VM_ID, "sha256": "0" * 64 if corrupt_receipt else digest}
            receipt.update(collection or {})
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

    def test_phase_events_do_not_count_as_frames_or_interrupt_measured_runs(self):
        phase = dict(format=1, entry="gui-phase", host=False, session="test-only", at_ms=2000,
                     direction="received", stage="candidate")
        viewer = samples(False)
        viewer.insert(2, phase)
        result = self.run_checker(samples(True), viewer)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["rendered_frames"], 80)
        self.assert_no_match(samples(True), [phase])
        result = self.run_checker(samples(True), [dict(phase, entry="console-phase"), *samples(False)])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected entry", result.stderr)

    def test_exchange_disk_source_still_requires_measured_matching_gui_endpoints(self):
        viewer = samples(False, "relay")
        guest = samples(True, "relay")
        result = self.run_checker(guest, viewer, "relay", collection=DISK_SOURCE)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual((report["guest_report_source"], report["rendered_frames"]),
                         ("Hyper-V exchange disk", 80))
        for key, value in (("peer", "other"), ("decoded_frames", 0)):
            broken = [dict(row, **{key: value}) for row in viewer]
            result = self.run_checker(guest, broken, "relay", collection=DISK_SOURCE)
            self.assertIn("No matching GUI session", result.stderr)
            self.assertNotEqual(result.returncode, 0)

    def test_exchange_disk_rejects_incomplete_identity_access_and_digest(self):
        for key in ("run_id", "vhd_id", "disk_guid", "partition_guid", "read_only"):
            with self.subTest(missing=key):
                incomplete = {k: v for k, v in DISK_SOURCE.items() if k != key}
                result = self.run_checker(samples(True), samples(False), collection=incomplete)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("guest report does not match", result.stderr)
        for key, value in (("vm_id", "not-a-guid"), ("vhd_id", "0" * 32), ("read_only", "true"),
                           ("source", "guest copy"), ("sha256", "0" * 64)):
            with self.subTest(key=key):
                result = self.run_checker(samples(True), samples(False), collection={**DISK_SOURCE, key: value})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("guest report does not match", result.stderr)


if __name__ == "__main__":
    unittest.main()
