"""Compare the ordinary DeskStream GUI reports from the guest host and physical viewer."""
import argparse
import hashlib
import json
from pathlib import Path
from uuid import UUID


def read_sessions(path, host):
    sessions = {}
    with path.open(encoding="utf-8") as stream:
        for number, line in enumerate(stream, 1):
            try:
                row = json.loads(line)
            except ValueError as exc:
                raise ValueError(f"{path}:{number}: incomplete or invalid JSON") from exc
            if row.get("entry") != "gui" or row.get("format") != 1 or row.get("host") is not host:
                raise ValueError(f"{path}:{number}: unexpected entry, version or session role")
            sessions.setdefault(row["session"], []).append(row)
    return sessions


def match(host_rows, viewer_rows, route, seconds):
    routes = {"relay"} if route == "relay" else {"direct", "lan"}
    starts = []
    for rows in (host_rows, viewer_rows):
        runs = []
        current = []
        for row in rows:
            if row["path"] not in routes or row["secure"] or not row["control_ready"]:
                if current:
                    runs.append(current)
                current = []
                continue
            if current:
                last = current[-1]
                time_ok = 0 < row["at_ms"] - last["at_ms"] <= 4000
                frames_ok = (row["host"] or (row["frames"] > last["frames"]
                                             and row["decoded_frames"] > last["decoded_frames"]))
                if not time_ok or not frames_ok:
                    runs.append(current)
                    current = []
            current.append(row)
        if current:
            runs.append(current)
        starts.append(runs)
    for hosts in starts[0]:
        for viewers in starts[1]:
            h, v = hosts[-1], viewers[-1]
            if not h["device"] or not v["device"] or h["device"] == v["device"]:
                continue
            if h["device"] != v["peer"] or v["device"] != h["peer"]:
                continue
            # The VM and physical PC use synchronized Windows clocks. Measure only overlapping samples.
            start = max(hosts[0]["at_ms"], viewers[0]["at_ms"])
            end = min(h["at_ms"], v["at_ms"])
            samples = [s for s in viewers if start <= s["at_ms"] <= end]
            if len(samples) < 2:
                continue
            a, b = samples[0], samples[-1]
            duration = (b["at_ms"] - a["at_ms"]) / 1000
            if duration < seconds or b["frames"] <= a["frames"] or b["decoded_frames"] <= a["decoded_frames"]:
                continue
            if not h.get("host_video") or h["host_video"] != b.get("host_video") or not b.get("decoder"):
                continue
            return dict(session=b["session"], route=b["path"], seconds=duration,
                        rendered_frames=b["frames"] - a["frames"],
                        fps=round((b["frames"] - a["frames"]) / duration, 2),
                        capture=h["host_video"], decoder=b["decoder"], width=b["width"], height=b["height"],
                        audio_buffers=b["audio_buffers"] - a["audio_buffers"])
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("guest", type=Path)
    parser.add_argument("viewer", type=Path)
    parser.add_argument("--route", required=True, choices=("direct", "relay"))
    parser.add_argument("--seconds", type=int, default=10)
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error("duration must be positive")
    receipt = json.loads(Path(str(args.guest) + ".hyperv.json").read_text(encoding="utf-8"))
    with args.guest.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if (receipt.get("source") != "PowerShell Direct" or receipt.get("vm_name") != "DeskStream-Win11-Test"
            or not UUID(receipt["vm_id"]).int or digest != receipt["sha256"].lower()):
        parser.error("guest report does not match its Hyper-V collection receipt")
    hosts = read_sessions(args.guest, True)
    viewers = read_sessions(args.viewer, False)
    for session in sorted(hosts.keys() & viewers.keys()):
        result = match(hosts[session], viewers[session], args.route, args.seconds)
        if result:
            result["guest_vm_id"] = receipt["vm_id"]
            print(json.dumps(result, ensure_ascii=False, indent=2))
            return
    raise SystemExit("No matching GUI session with the required route, peer identities, capture and advancing presentation counters.")


if __name__ == "__main__":
    main()
