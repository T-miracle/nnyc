"""Exercise cold lock, a second lock and both resumes on one real WebRTC peer.

The test uses a synthetic desktop and never locks the Windows machine running it.
"""
import argparse
import json
import queue
import subprocess
import threading
import time

from loopback import read, send


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe")
    args = parser.parse_args()
    events = queue.Queue()
    peers = {}
    try:
        for role in ("host", "viewer"):
            proc = subprocess.Popen([args.exe, role], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    text=True, encoding="utf-8", creationflags=subprocess.CREATE_NO_WINDOW)
            peers[role] = proc
            threading.Thread(target=read, args=(role, proc, events), daemon=True).start()
        send(peers["viewer"], {"type": "init", "headless": True})
        send(peers["host"], {"type": "init", "desktop_paused": True, "profile": "low", "test_source": True})
        channels = set()
        offers = 0
        received = []
        phase = "connect"
        presented = []
        payload = {"op": "test_lock_record", "sample": "A" * 105000}
        deadline = time.monotonic() + 75
        while time.monotonic() < deadline:
            try:
                role, event = events.get(timeout=0.5)
            except queue.Empty:
                continue
            kind = event["type"]
            if kind in ("sdp", "ice"):
                send(peers["viewer" if role == "host" else "host"], event)
                offers += int(event.get("kind") == "offer")
            elif kind in ("error", "exit", "startup_blocked"):
                raise RuntimeError((role, event.get("message", kind)))
            elif kind == "channel":
                assert event["open"], "data channel closed during a desktop switch"
                channels.add(role)
                if channels == {"host","viewer"} and phase == "connect":
                    phase = "cold"
                    send(peers["host"], {"type":"data","payload":payload})
            elif kind == "data" and role == "viewer":
                assert event["payload"] == payload
                received.append(phase)
            elif role == "host" and kind == "stats" and phase in ("cold", "locked") and phase in received:
                if event.get("encoder"):
                    continue
                epoch = 1 if phase == "cold" else 2
                phase = "resuming"
                send(peers["viewer"], {"type":"watch_frame","nonce":f"resume-{epoch}","epoch":epoch})
                send(peers["host"], {"type":"resume_desktop","epoch":epoch,"max_fps":60})
            elif kind == "frame_presented" and role == "viewer":
                assert phase == "resuming"
                presented.append(event["nonce"])
                if len(presented) == 2:
                    assert presented == ["resume-1","resume-2"] and offers == 1
                    print(json.dumps({"offers":offers, "lock_channel_records":received,
                                      "confirmed_video_frames":presented, "source":"synthetic"}))
                    return
                phase = "locked"
                send(peers["host"], {"type":"pause_desktop"})
                send(peers["host"], {"type":"data","payload":payload})
        raise TimeoutError(f"{phase} / {presented}")
    finally:
        for peer in peers.values():
            if peer.poll() is None:
                try:
                    send(peer, {"type":"close"})
                    peer.wait(timeout=4)
                except (OSError,subprocess.TimeoutExpired):
                    peer.kill()
                    peer.wait()


if __name__ == "__main__":
    main()
