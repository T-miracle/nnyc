"""Compare physical host and viewer GUI JSONL reports from the same DeskStream session."""
import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path


PHASES = {
    ("received", "accepted"),
} | {
    ("local", stage) for stage in ("guard_armed", "monitor_selected", "worker_started",
                                   "media_start_failed", "media_worker_error", "media_worker_exit", "media_ready",
                                   "channel_open", "channel_closed")
} | {
    (direction, stage) for direction in ("sent", "received") for stage in ("offer", "answer", "candidate")
}
ROUTES = {"unknown", "lan", "direct", "relay"}
COUNTERS = ("packets_received", "decoded_frames", "frames", "audio_buffers", "non_silent_audio_buffers")


def read_sessions(path, host):
    """Keep phase rows in write order. The Hyper-V acceptance checker intentionally skips them."""
    sessions = defaultdict(list)
    with path.open(encoding="utf-8-sig") as stream:
        for n, line in enumerate(stream, 1):
            try:
                row = json.loads(line)
                if (not isinstance(row, dict) or row.get("format") != 1
                        or row.get("host") is not host or row.get("entry") not in ("gui", "gui-phase")
                        or not isinstance(row.get("session"), str) or not row["session"]):
                    raise ValueError("expected a GUI record for this role and a session ID")
                if row["entry"] == "gui-phase":
                    if not all(isinstance(row.get(k), str) and row[k] for k in ("direction", "stage")):
                        raise ValueError("missing direction or stage in a phase record")
                if row["entry"] == "gui":
                    if not all(isinstance(row.get(k), str) and row[k] for k in ("device", "peer")):
                        raise ValueError("missing device identity in a media sample")
                    if row["device"] == row["peer"]:
                        raise ValueError("device and peer IDs are identical")
                sessions[row["session"]].append(row)
            except (TypeError, ValueError) as exc:
                raise ValueError(f"{path.name} line {n}: {exc}") from exc
    return sessions


def summarize(rows):
    """Count milestones and expose their first local record indices rather than comparing clocks."""
    phases = Counter()
    first = {}
    devices = set()
    routes = []
    peaks = dict.fromkeys(COUNTERS)
    samples = ready = 0
    for index, row in enumerate(rows, 1):
        if row["entry"] == "gui-phase":
            # Keep later milestone indices accurate, but only expose names this reader understands.
            if (row["direction"], row["stage"]) not in PHASES:
                continue
            key = f'{row["direction"]}/{row["stage"]}'
            phases[key] += 1
            first.setdefault(key, index)
            continue
        samples += 1
        devices.add((row["device"], row["peer"]))
        route = row.get("path")
        if route in ROUTES and (not routes or routes[-1] != route):
            routes.append(route)
        ready += row.get("control_ready") is True
        for key in COUNTERS:
            value = row.get(key)
            if type(value) is int and value >= 0:
                peaks[key] = value if peaks[key] is None else max(value, peaks[key])
    if len(devices) > 1:
        raise ValueError("endpoint identities changed in a single session")
    return (next(iter(devices), None),
            dict(samples=samples, phases=phases, first_phase_row=first, paths_in_order=routes,
                 peaks=peaks, control_ready_samples=ready))


def finding(h, v):
    """Find the last evidenced boundary; later media evidence takes precedence over missing logs."""
    counts = v["peaks"]
    if counts["frames"]:
        return "Viewer presented a video frame in this session."
    if counts["decoded_frames"]:
        return "Viewer decoded video. A presented frame is unconfirmed."
    if counts["packets_received"]:
        return "Viewer received RTP. A decoded video frame is unconfirmed; RTP counts include audio."
    if h["phases"]["local/channel_open"] or v["phases"]["local/channel_open"]:
        return "A data channel opened. Viewer RTP reception and first frame are unconfirmed."
    if any(route != "unknown" for route in h["paths_in_order"] + v["paths_in_order"]):
        return "An ICE path was reported. Channel opening and first frame are unconfirmed."
    if v["control_ready_samples"]:
        return "Viewer reported control ready. Positive video counters are absent from these samples."
    if h["phases"]["received/answer"]:
        return "Host received an answer. A selected ICE path and channel opening are unconfirmed."
    if v["phases"]["sent/answer"]:
        return "Viewer wrote an answer to its WebSocket. Host receipt is unconfirmed."
    if v["phases"]["received/offer"]:
        return "Viewer received an offer. A viewer answer written to its WebSocket is unconfirmed."
    if h["phases"]["sent/offer"]:
        return "Host wrote an offer to its WebSocket. Viewer receipt is unconfirmed."
    # Count each explicit failure independently of its cause. Retain any earlier milestone
    # even when a partial log stops before the error or the worker-ready notification.
    notes = []
    if h["phases"]["local/media_start_failed"]:
        notes.append("Host reported a media startup failure.")
    if h["phases"]["local/media_worker_error"]:
        notes.append("Host reported a media worker or IPC error.")
    if h["phases"]["local/media_worker_exit"]:
        notes.append("Host recorded a media worker exit.")
    for stage, boundary in (
        ("local/media_ready", "Host media became ready. An offer written to its WebSocket is unconfirmed."),
        ("local/worker_started", "Host started its media worker. Worker readiness is unconfirmed."),
        ("local/monitor_selected", "Host selected a monitor. Media worker startup is unconfirmed."),
        ("local/guard_armed", "Host armed its session guard. Monitor selection is unconfirmed."),
        ("received/accepted", "Host received session acceptance. Guard arming is unconfirmed."),
    ):
        if h["phases"][stage]:
            notes.append(boundary)
            break
    return " ".join(notes) or "Host media readiness and offer transmission are unconfirmed by these reports."


def compare(host, viewer):
    shared = []
    for session, host_rows in host.items():
        if session not in viewer:
            continue
        hi, h = summarize(host_rows)
        vi, v = summarize(viewer[session])
        if hi and vi and hi != vi[::-1]:
            raise ValueError("device and peer IDs do not match across the two roles")
        shared.append(dict(session=session, paired_by="session, roles and reciprocal device IDs" if hi and vi
                           else "session and roles only (endpoint samples missing)",
                           finding=finding(h, v), host=h, viewer=v))
    return dict(shared_sessions=shared, host_only=sorted(host.keys() - viewer.keys()),
                viewer_only=sorted(viewer.keys() - host.keys()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("viewer", type=Path)
    args = parser.parse_args()
    try:
        report = compare(read_sessions(args.host, True), read_sessions(args.viewer, False))
    except (OSError, ValueError) as exc:
        parser.exit(2, f"Cannot compare reports: {exc}\n")
    print(json.dumps(report, indent=2))
    return 0 if report["shared_sessions"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
