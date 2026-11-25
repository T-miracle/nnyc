"""Compare the ordinary DeskStream GUI reports from the guest host and physical viewer."""
import argparse
import hashlib
import json
from pathlib import Path
from uuid import UUID


def read_receipt(guest):
    receipt = json.loads(Path(str(guest) + ".hyperv.json").read_text(encoding="utf-8"))
    if not isinstance(receipt, dict) or receipt.get("vm_name") != "DeskStream-Win11-Test":
        raise ValueError("unexpected guest identity")
    ids = ["vm_id"]
    if receipt.get("source") == "Hyper-V exchange disk":
        if receipt.get("read_only") is not True:
            raise ValueError("expected a read-only collection")
        ids.extend(("run_id", "vhd_id", "disk_guid", "partition_guid"))
    elif receipt.get("source") != "PowerShell Direct":
        raise ValueError("unknown collection source")
    for key in ids:
        value = receipt.get(key)
        if not isinstance(value, str) or not UUID(value).int:
            raise ValueError(f"invalid {key}")
    with guest.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if not isinstance(receipt.get("sha256"), str) or receipt["sha256"].lower() != digest:
        raise ValueError("SHA-256 mismatch")
    return receipt


def read_sessions(path, host):
    sessions = {}
    with path.open(encoding="utf-8") as stream:
        for number, line in enumerate(stream, 1):
            try:
                row = json.loads(line)
            except ValueError as exc:
                raise ValueError(f"{path}:{number}: incomplete or invalid JSON") from exc
            if row.get("format") != 1 or row.get("host") is not host:
                raise ValueError(f"{path}:{number}: unexpected version or session role")
            if row.get("entry") == "gui-phase":
                continue
            if row.get("entry") != "gui":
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
    try:
        receipt = read_receipt(args.guest)
    except (OSError, ValueError) as exc:
        parser.error(f"guest report does not match its Hyper-V collection receipt: {exc}")
    hosts = read_sessions(args.guest, True)
    viewers = read_sessions(args.viewer, False)
    for session in sorted(hosts.keys() & viewers.keys()):
        result = match(hosts[session], viewers[session], args.route, args.seconds)
        if result:
            result["guest_vm_id"] = receipt["vm_id"]
            result["guest_report_source"] = receipt["source"]
            print(json.dumps(result, ensure_ascii=False, indent=2))
            return
    raise SystemExit("No matching GUI session with the required route, peer identities, capture and advancing presentation counters.")


if __name__ == "__main__":
    main()
