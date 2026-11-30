"""Offline marker self-test. This pipeline contains only synthetic video, H.264 and a memory sink."""

import argparse
from contextlib import ExitStack, contextmanager
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from session_latency import Marker, summary


@contextmanager
def pipeline(sdk, plugin, software, jitter_ms=None):
    env = os.environ.copy()
    env.update(GST_TRACERS="deskmarker", GST_PLUGIN_PATH_1_0=str(plugin.resolve()))
    with ExitStack() as stack:
        marker = Marker(stack)
        env["DESK_LAB_MARKER_MAP"] = marker.name
        if software:
            source = ["videotestsrc", "name=source", "is-live=true", "pattern=ball"]
            encode = ["x264enc", "tune=zerolatency", "speed-preset=ultrafast"]
            decode = "avdec_h264"
            caps = "video/x-raw,format=NV12,width=1280,height=720,framerate=30/1"
        else:
            source = ["d3d11testsrc", "name=source", "is-live=true", "pattern=snow"]
            encode = ["nvd3d11h264enc", "zerolatency=true"]
            decode = "d3d11h264dec"
            caps = "video/x-raw(memory:D3D11Memory),format=NV12,width=1920,height=1080,framerate=60/1"
        rtp = ([] if jitter_ms is None else
               ["!", "rtph264pay", "pt=96", "!", "rtpjitterbuffer", "latency=" + str(jitter_ms),
                "!", "rtph264depay", "!", "h264parse"])
        args = [sdk / "bin/gst-launch-1.0.exe", "-q", *source, "!", "capsfilter",
                "name=scale", "caps=" + caps, "!", *encode, "!", "h264parse",
                *rtp, "!", decode, "!", "fakesink", "name=picture", "sync=false", "async=false"]
        proc = subprocess.Popen(args, env=env, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline = time.monotonic() + 20
            while not struct.unpack_from("<q", marker.mem, 8)[0]:
                if proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f"offline decoder did not produce a frame; exit={proc.poll()}")
                time.sleep(0.005)
            yield marker
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)


def check(sdk, plugin, software):
    with pipeline(sdk, plugin, software) as marker:
        samples = [marker.event(i, marker.now()) for i in (1, 165, 42, 254)]
        print(f"{'software' if software else 'hardware'} matched four distinct marker IDs (ms): {samples}")


def jitter_batch(sdk, plugin, jitter_ms, samples):
    with pipeline(sdk, plugin, False, jitter_ms) as marker:
        time.sleep(0.5)
        marker.event(255, marker.now())
        base = marker.now()
        frame_ticks = marker.frequency / 60
        output = []
        for serial in range(1, samples + 1):
            # Schedule against the free-running QPC clock to cover the whole synthetic frame period.
            phase = (serial * 13 % 37) / 37
            frames = int((marker.now() - base) / frame_ticks) + 2
            target = base + (frames + phase) * frame_ticks
            remaining = (target - marker.now()) / marker.frequency
            if remaining > 0.001:
                time.sleep(remaining - 0.001)
            while marker.now() < target:
                pass
            tick = marker.now()
            item = {"serial": serial, "qpc_phase_ms": round(1000 * ((tick - base) % frame_ticks) / marker.frequency, 3)}
            try:
                item["decoded_ms"] = marker.event(serial, tick)
            except TimeoutError:
                item["decoded_ms"] = None
            output.append(item)
        _, _, _, _, marked, read = struct.unpack_from("<iiqqii", marker.mem)
    values = [s["decoded_ms"] for s in output if s["decoded_ms"] is not None]
    return {"latency_setting_ms": jitter_ms, "sent_ids": samples, "received_ids": len(values),
            "missing_ids": [s["serial"] for s in output if s["decoded_ms"] is None],
            "tracer_writes_including_warmup": marked, "tracer_pixel_reads_including_warmup": read,
            "timing": summary(values), "samples": output}


def compare_buffers(sdk, plugin, path, rounds, samples):
    runs = []
    for i in range(rounds):
        for latency in ((40, 12) if i % 2 == 0 else (12, 40)):
            result = jitter_batch(sdk, plugin, latency, samples)
            result["pair"] = i + 1
            runs.append(result)
            print(f"pair {i + 1}, {latency} ms buffer: {result['received_ids']}/{samples}, {result['timing']}", flush=True)
    totals = {}
    for latency in (40, 12):
        values = [s["decoded_ms"] for run in runs if run["latency_setting_ms"] == latency for s in run["samples"]]
        totals[str(latency)] = {"sent_ids": len(values), "missed_ids": values.count(None),
                                "timing": summary([v for v in values if v is not None])}
    report = {
        "protocol": "1080p60 NV12 D3D11 synthetic snow, nvd3d11h264enc zerolatency, H.264 RTP pay/jitter/depay in memory, d3d11h264dec, unsynchronized fakesink",
        "endpoint": "shared-memory marker request QPC to decoded sink pad entry QPC for matching pixels",
        "exclusions": "No GUI, desktop capture, input channel, ICE, socket, packet impairment or display scanout. Tracer GPU mapping and frame scheduling are included.",
        "marker_sha256": hashlib.sha256((plugin / "gstdeskmarker.dll").read_bytes()).hexdigest(),
        "summary": totals, "runs": runs,
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(totals))
    if any(value["missed_ids"] for value in totals.values()):
        raise RuntimeError(f"Missing decoded marker(s); incomplete samples retained in {path}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--marker", type=Path, required=True)
    parser.add_argument("--compare-buffers", type=Path, metavar="REPORT", help="Alternate 40/12 ms in an in-memory hardware H.264/RTP pipeline")
    parser.add_argument("--rounds", type=int, default=4)
    parser.add_argument("--samples", type=int, default=37)
    args = parser.parse_args()
    if args.compare_buffers:
        if args.rounds < 3 or not 30 <= args.samples <= 254:
            parser.error("use at least 3 paired rounds and 30 to 254 marker IDs")
        compare_buffers(args.sdk, args.marker, args.compare_buffers, args.rounds, args.samples)
    else:
        for software in (False, True):
            check(args.sdk, args.marker, software)
