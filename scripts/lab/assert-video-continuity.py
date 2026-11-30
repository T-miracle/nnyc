"""Check a bounded ordinary-desktop interval in a sanitized GUI session report."""
import argparse
import json
import sys


def inspect(rows, max_stall_ms, min_fps=0):
    """Check display continuity and optional throughput from elapsed time/counters."""
    if len(rows) < 5:
        raise ValueError("At least five ordinary-desktop samples are required")
    anchor = rows[0]
    last_progress = anchor["at_ms"]
    worst_stall = 0
    resets = 0
    gaps = []
    for previous, current in zip(rows, rows[1:]):
        gaps.append(current["at_ms"] - previous["at_ms"])
        if current["frames"] < previous["frames"]:
            resets += 1
        if current["frames"] != previous["frames"]:
            last_progress = current["at_ms"]
        else:
            worst_stall = max(worst_stall, current["at_ms"] - last_progress)
    sessions = len({row["session"] for row in rows})
    elapsed_ms = rows[-1]["at_ms"] - anchor["at_ms"]
    displayed_fps = (rows[-1]["frames"] - anchor["frames"]) * 1000 / elapsed_ms
    result = {
        "samples": len(rows), "sessions": sessions, "counter_resets": resets,
        "from_ms": anchor["at_ms"], "until_ms": rows[-1]["at_ms"],
        "first_frames": anchor["frames"], "last_frames": rows[-1]["frames"],
        "longest_no_new_frame_ms": worst_stall, "longest_sample_gap_ms": max(gaps),
        "average_fps": sum(row["fps"] for row in rows) / len(rows),
        "maximum_stall_ms": max_stall_ms,
        "displayed_fps": displayed_fps, "minimum_fps": min_fps,
    }
    result["result"] = "PASS" if (
        sessions == 1 and resets == 0 and rows[-1]["frames"] > anchor["frames"]
        and worst_stall <= max_stall_ms and max(gaps) <= max_stall_ms
        and displayed_fps >= min_fps
    ) else "FAIL"
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report")
    parser.add_argument("--from-ms", type=int, required=True)
    parser.add_argument("--until-ms", type=int, required=True)
    parser.add_argument("--max-stall-ms", type=int, default=1500)
    parser.add_argument("--min-fps", type=float, default=0,
                        help="Minimum delivered fps, using counter deltas rather than the configured rate")
    args = parser.parse_args()
    if args.until_ms <= args.from_ms or args.max_stall_ms <= 0 or args.min_fps < 0:
        parser.error("Choose an increasing interval and a positive stall limit")
    rows = []
    with open(args.report, encoding="utf-8-sig") as source:
        for line in source:
            row = json.loads(line)
            if (row.get("entry") == "gui" and not row.get("host")
                    and row.get("desktop_state") == "interactive"
                    and args.from_ms <= row["at_ms"] <= args.until_ms):
                rows.append(row)
    result = inspect(rows, args.max_stall_ms, args.min_fps)
    print(json.dumps(result, indent=2))
    return 0 if result["result"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
