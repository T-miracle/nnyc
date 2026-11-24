"""Verify a new RTC viewer cannot acknowledge an old worker's rendered frames."""
import argparse
import json
import queue
import subprocess
import threading
import time

from loopback import read, send


class Session:
    """One isolated, instrumented host/viewer worker pair with independent IPC and SDP."""

    def __init__(self, exe):
        self.exe = exe
        self.workers = {}
        self.events = queue.Queue()
        self.viewer_stats = []
        self.open_channels = set()
        self.offer_fingerprint = None
        self.last_payload = None

    def start(self, role):
        proc = subprocess.Popen([self.exe, role], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                text=True, encoding="utf-8")
        self.workers[role] = proc
        threading.Thread(target=read, args=(role, proc, self.events), daemon=True).start()
        config = {"headless": True, "muted": True} if role == "viewer" else {
            "test_source": True, "profile": "low"}
        send(proc, {"type": "init", **config})

    def step(self):
        try:
            role, event = self.events.get(timeout=0.05)
        except queue.Empty:
            return
        other = "host" if role == "viewer" else "viewer"
        kind = event["type"]
        if kind in ("sdp", "ice"):
            if kind == "sdp" and role == "host":
                fingerprint = next(line for line in event["sdp"].splitlines()
                                   if line.startswith("a=fingerprint:"))
                self.offer_fingerprint = fingerprint
            send(self.workers[other], event)
        elif kind == "stats" and role == "viewer":
            self.viewer_stats.append(event)
        elif kind == "channel" and event["open"]:
            self.open_channels.add(role)
        elif kind == "data" and role == "viewer":
            self.last_payload = event["payload"]
        elif kind in ("exit", "error"):
            raise RuntimeError(f"{role}: {event}")

    def rendered(self):
        return self.viewer_stats[-1]["frames"] if self.viewer_stats else 0

    def close(self):
        for proc in self.workers.values():
            if proc.poll() is None:
                try:
                    send(proc, {"type": "close"})
                except OSError:
                    pass
        for proc in self.workers.values():
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        self.workers.clear()


def wait_for(check, *sessions):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        for session in sessions:
            session.step()
        if check():
            return
    raise TimeoutError("RTC worker measurement did not arrive")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    args = parser.parse_args()
    old, new = Session(args.exe), Session(args.exe)
    try:
        old.start("viewer")
        old.start("host")
        wait_for(lambda: old.rendered() >= 5, old)
        baseline = old.rendered()
        new.start("viewer")
        # Deliberately leave the prior sender and receiver streaming during both new samples.
        wait_for(lambda: len(new.viewer_stats) >= 2 and old.rendered() > baseline, old, new)
        assert all(sample["frames"] == sample["decoded_frames"] == sample["packets_received"] == 0
                   for sample in new.viewer_stats)
        old_final = old.rendered()
        zero_samples = len(new.viewer_stats)
        old.close()
        new.start("host")
        wait_for(lambda: new.rendered() >= 5 and len(new.open_channels) == 2, new)
        assert old.offer_fingerprint != new.offer_fingerprint
        challenge = {"op": "frame_check", "nonce": "new-session-only"}
        send(new.workers["host"], {"type": "data", "payload": challenge})
        wait_for(lambda: new.last_payload == challenge, new)
        print(json.dumps({"old_frames_before_new_viewer": baseline, "old_frames_at_close": old_final,
                          "new_viewer_zero_samples": zero_samples, "new_viewer_rendered": new.rendered(),
                          "new_dtls_identity": True, "new_channel_challenge": True}))
    finally:
        new.close()
        old.close()


if __name__ == "__main__":
    main()
