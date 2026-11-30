"""Time an isolated local DeskStream WebRTC session using packaged Windows binaries."""

import argparse
from contextlib import ExitStack
import ctypes
import hashlib
import json
import math
import mmap
import os
from pathlib import Path
import re
import secrets
import statistics
import struct
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from test_session import Process, require, runtime_environment


SIGNAL_LISTEN = "127.0.0.1:0"


def firewall_preflight(checker, media, runtime=None):
    """Ask a known newer checker about the exact media program path without launching the target."""
    verifier = checker.resolve(strict=True)
    worker = media.resolve(strict=True)
    if verifier.name.lower() != "desk-media.exe" or worker.name.lower() != "desk-media.exe":
        raise ValueError("supply DeskStream's original desk-media.exe paths")
    env = runtime_environment(argparse.Namespace(sdk=runtime), verifier.parent)
    for private_root in ("gstreamer", "runtime"):
        private_bin = verifier.parent / private_root / "bin"
        if private_bin.is_dir():
            env["PATH"] = str(private_bin) + os.pathsep + env.get("PATH", "")
            break
    # Only the media worker gathers ICE candidates on LAN interfaces. The local
    # signal process binds SIGNAL_LISTEN, and desk-client connects out to that socket.
    result = subprocess.run(
        [str(verifier), "firewall-check", str(worker)], shell=False, env=env, cwd=verifier.parent,
        stdin=subprocess.DEVNULL, capture_output=True, text=True, encoding="utf-8", timeout=20,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        verdict = json.loads(result.stdout)
    except ValueError as error:
        raise RuntimeError("The checker did not return a firewall verdict. Use --firewall-checker "
                           "to point at a build supporting firewall-check <media-path>.") from error
    if not isinstance(verdict, dict) or verdict.get("type") != "firewall_check":
        raise RuntimeError("Unrecognized firewall-check result; no fixture was started.")
    if result.returncode != 0 or verdict.get("permit") is not True:
        raise RuntimeError(f"{worker}: {verdict.get('message', 'no permission verdict')}")
    return {"media": str(worker), "checker": str(verifier), "verdict": verdict, "signal_listen": SIGNAL_LISTEN}


class Marker:
    """Local QPC clock and IPC for the optional test-only source/sink tracer."""

    def __init__(self, stack):
        self.name = "Local\\DeskStream-marker-" + secrets.token_hex(16)
        self.mem = stack.enter_context(mmap.mmap(-1, 32, tagname=self.name))
        frequency = ctypes.c_longlong()
        ctypes.windll.kernel32.QueryPerformanceFrequency(ctypes.byref(frequency))
        self.frequency = frequency.value

    def now(self):
        value = ctypes.c_longlong()
        ctypes.windll.kernel32.QueryPerformanceCounter(ctypes.byref(value))
        return value.value

    def elapsed(self, start, tick):
        return round(1000 * (tick - start) / self.frequency, 3)

    def event(self, serial, start):
        # A single writer and aligned LONG publish a request only after the host sink
        # observed the corresponding input. The tracer acknowledges exact decoded pixels.
        struct.pack_into("<i", self.mem, 0, serial)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            _, seen, _, tick, _, _ = struct.unpack_from("<iiqqii", self.mem)
            if seen == serial:
                return self.elapsed(start, tick)
            time.sleep(0.001)
        state = struct.unpack_from("<iiqqii", self.mem)
        raise TimeoutError(f"test marker {serial} missing at decoded sink: {state}")


def milliseconds(start):
    return round((time.perf_counter_ns() - start) / 1_000_000, 3)


def summary(values):
    if not values:
        return None
    ordered = sorted(values)
    return {"n": len(values), "median_ms": round(statistics.median(values), 3),
            "p95_ms": ordered[math.ceil(len(ordered) * 0.95) - 1], "max_ms": ordered[-1]}


def view(peer):
    # Avoid the existing fixture's per-poll disk writes in the timed interval.
    peer.send("inspect")
    packet = json.loads(peer.line())
    require(packet.get("type") == "view", "expected client inspection")
    return packet["view"]


def wait_view(peer, predicate, timeout=50, interval=0.01):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        snapshot = view(peer)
        if predicate(snapshot):
            return snapshot
        time.sleep(interval)
    raise TimeoutError(f"{peer.name}: timed out, status={snapshot.get('status')}")


def login(stack, name, client, work, env, url, user, password):
    peer = Process(stack, name, [client, "--console", "--lab", "--profile", work / name], work, env)
    require(json.loads(peer.line(15)).get("type") == "ready", "client failed to start")
    wait_view(peer, lambda v: "lab_clipboard" in v)
    peer.send("login", server=url, user=user, password=password, name=name)
    signed = wait_view(peer, lambda v: v["online"] and v["signed"] and v["device"])
    return peer, signed["device"]


def run_session(viewer, host, host_id, inputs, marker, settle):
    milestones = {}
    if marker:
        marker.mem[:] = bytes(32)
        connect_tick = marker.now()
    started = time.perf_counter_ns()
    viewer.send("connect", id=host_id)
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        snapshot = view(viewer)
        elapsed = milliseconds(started)
        for label, available in (
            ("session", snapshot["session"]), ("channel", snapshot["channel"]),
            ("decoded_frame_report", snapshot["rendered"] > 0),
            ("control_ready", snapshot["control_ready"]),
        ):
            if available:
                milestones.setdefault(label, elapsed)
        if len(milestones) == 4:
            break
        time.sleep(0.01)
    else:
        raise TimeoutError(f"connect: {milestones}, status={snapshot.get('status')}")
    host_view = wait_view(host, lambda v: v["host"] and v["session"] == snapshot["session"]
                          and (v.get("stats") or {}).get("capture_source"))
    snapshot = wait_view(viewer, lambda v: (v.get("stats") or {}).get("path") in ("lan", "direct"))
    hstats = host_view["stats"]
    vstats = snapshot["stats"]
    if marker:
        first_tick = struct.unpack_from("<q", marker.mem, 8)[0]
        require(first_tick >= connect_tick, "tracer did not record the first decoded sink buffer")
        milestones["decoded_sink"] = marker.elapsed(connect_tick, first_tick)
    require(hstats["capture_source"] in ("test_pattern", "videotestsrc", "d3d11testsrc"),
            f"unexpected lab capture source: {hstats['capture_source']}")
    time.sleep(settle)
    vstats = view(viewer)["stats"]
    network = {k: vstats.get(k) for k in ("path", "rtt_ms", "video_jitter_ms", "packets_lost",
                                          "packets_received", "playout_buffer_ms", "fps")}
    samples = []
    for i in range(inputs):
        # Alternation distinguishes a newly delivered event from the last published snapshot.
        payload = ({"op": "point", "x": 0.4, "y": 0.6} if i % 2 == 0 else
                   {"op": "wheel", "dx": 0, "dy": 120})
        expected = "单机输入测试 · " + payload["op"]
        start = time.perf_counter_ns()
        start_tick = marker.now() if marker else None
        viewer.send("remote", payload=payload)
        wait_view(host, lambda v: v["status"] == expected, timeout=8, interval=0.001)
        sample = {"op": payload["op"], "ms": milliseconds(start)}
        if marker:
            sample["decoded_marker_ms"] = marker.event(i + 1, start_tick)
        samples.append(sample)
        # Spread samples across the encoder and desktop client scheduling cycles.
        time.sleep(0.012 + 0.001 * (i % 7))
    viewer.send("end")
    for peer in (viewer, host):
        wait_view(peer, lambda v: not v["session"] and not v["channel"])
    return {"connect_ms": milestones, "input": samples,
            "capture": hstats.get("capture_source"), "encoder": hstats.get("encoder"),
            "decoder": vstats.get("decoder"), "route": vstats.get("path"),
            "width": vstats.get("width"), "height": vstats.get("height"), "network_before_inputs": network}


def run(args, work, firewall):
    packaged = args.bin_dir.resolve()
    signal = args.signal.resolve()
    client = packaged / "desk-client.exe"
    require(signal.name.lower() == "desk-signal.exe", "expected original desk-signal.exe filename")
    env = runtime_environment(args, packaged)
    user = "latency-fixture"
    password = secrets.token_urlsafe(24)
    command = [signal, "--db", work / "signal.sqlite"]
    subprocess.run([*command, "user", "add", user], check=True, capture_output=True, env=env,
                   input=password + "\n", encoding="utf-8", timeout=15)
    report = {
        "definitions": {
            "connect_ms": "console connect flush to first observation in viewer snapshot; decoded_frame_report uses the client's sampled count of decoded video buffers",
            "input": "console command through RTCDataChannel to observed isolated host handler; includes snapshot publication and 1 ms requested polling interval",
            "cache": "the first session in each group starts fresh client processes and profiles; later sessions reuse them; OS and GPU driver caches are unmanaged",
            "video": "headless decoded synthetic video; fixture input does not change any source pixels",
        },
        "sha256": {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                   for p in (client, packaged / "desk-media.exe", signal)},
        "sessions": [], "input_settle_seconds": args.settle, "firewall_preflight": firewall,
    }
    if args.marker:
        plugin = (args.marker / "gstdeskmarker.dll").resolve()
        require(plugin.is_file(), "build the marker before using --marker")
        env["GST_PLUGIN_PATH_1_0"] = str(plugin.parent)
        env["GST_TRACERS"] = "deskmarker"
        report["sha256"][plugin.name] = hashlib.sha256(plugin.read_bytes()).hexdigest()
        report["definitions"]["decoded_sink"] = "viewer connect command to first buffer at the headless decoded picture sink; same Windows QPC for both events"
        report["definitions"]["video"] = "after a distinct point/wheel reaches the isolated host input handler, fixture stamps a contrast-coded 8-bit event ID into the synthetic video; viewer checks decoded pixels, preamble and complementary row; measured from console input through H.264/WebRTC to entry of the matching sink buffer, includes host fixture reaction and GPU mapping, excludes display scan-out"
    with ExitStack() as servers:
        server = Process(servers, "signal", [*command, "serve", "--listen", SIGNAL_LISTEN], work, env)
        match = re.fullmatch(r"desk-signal listening on (127\.0\.0\.1:\d+)", server.line(12))
        require(match, "signal did not bind loopback")
        url = "http://" + match.group(1)
        for group in range(args.groups):
            trial = work / f"group-{group+1}"
            trial.mkdir()
            private = env.copy()
            with ExitStack() as clients:
                marker = Marker(clients) if args.marker else None
                if marker:
                    private["GST_REGISTRY_1_0"] = str(trial / "gst-registry.bin")
                    private["DESK_LAB_MARKER_MAP"] = marker.name
                host, host_id = login(clients, "host", client, trial, private, url, user, password)
                viewer, viewer_id = login(clients, "viewer", client, trial, private, url, user, password)
                require(host_id != viewer_id, "fixture profiles collided")
                host.send("allow", enabled=True)
                wait_view(host, lambda v: v["allow"])
                viewer.send("refresh")
                wait_view(viewer, lambda v: any(d["id"] == host_id for d in v["devices"]))
                for trial_index in range(args.sessions):
                    result = run_session(viewer, host, host_id, args.inputs, marker, args.settle)
                    result.update(group=group+1, cache="reused" if trial_index else "fresh")
                    report["sessions"].append(result)
                    print(f"{result['cache']} {result['connect_ms']} input={summary([i['ms'] for i in result['input']])}", flush=True)
                    args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    report["summary"] = {
        cache: {key: summary([r["connect_ms"][key] for r in report["sessions"] if r["cache"] == cache])
                for key in report["sessions"][0]["connect_ms"]}
        for cache in ("fresh", "reused")
    }
    report["summary"]["input"] = summary([i["ms"] for r in report["sessions"] for i in r["input"]])
    if args.marker:
        report["summary"]["decoded_marker"] = summary([i["decoded_marker_ms"] for r in report["sessions"] for i in r["input"]])
    args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--signal", type=Path)
    parser.add_argument("--sdk", type=Path)
    parser.add_argument("--groups", type=int, default=3)
    parser.add_argument("--sessions", type=int, default=3)
    parser.add_argument("--inputs", type=int, default=20)
    parser.add_argument("--settle", type=float, default=4.0, help="seconds of connected steady-state before input samples")
    parser.add_argument("--marker", type=Path, help="directory containing the optional gstdeskmarker.dll lab tracer")
    parser.add_argument("--report", type=Path)
    parser.add_argument("--firewall-checker", type=Path, required=True,
                        help="trusted current desk-media.exe implementing the read-only firewall-check command; can inspect older packages")
    parser.add_argument("--preflight-only", action="store_true", help="read current Windows firewall policy and exit before starting any fixture")
    args = parser.parse_args()
    if os.name != "nt" or min(args.groups, args.sessions, args.inputs) < 1:
        parser.error("requires Windows and positive sample counts")
    if not args.preflight_only and not all((args.signal, args.report)):
        parser.error("--signal and --report are required for a session")
    if not math.isfinite(args.settle) or args.settle < 0:
        parser.error("--settle requires a finite, non-negative interval")
    if args.marker and args.inputs > 255:
        parser.error("encoded marker IDs require --inputs <= 255")
    try:
        firewall = firewall_preflight(args.firewall_checker, args.bin_dir / "desk-media.exe", args.sdk)
    except (OSError, RuntimeError, KeyError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(2, f"RTC preflight stopped: {error}\n")
    if args.preflight_only:
        print(json.dumps(firewall, ensure_ascii=True))
        sys.exit(0)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    if args.report.exists():
        parser.error("--report already exists")
    with tempfile.TemporaryDirectory(prefix="DeskStream-latency-") as temp:
        run(args, Path(temp), firewall)
