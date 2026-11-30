"""Verify the Windows applications over a real local signaling and WebRTC session."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack

ROOT = Path(__file__).resolve().parents[1]
CHUNK = 12 * 1024


def wait_for(description, condition, timeout=35, interval=0.12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = condition()
        if result:
            return result
        time.sleep(interval)
    raise TimeoutError(description)


def runtime_environment(args, bin_dir):
    env = os.environ.copy()
    # A local-direct test must not inherit production ICE credentials.
    for key in ("DESK_STUN_URLS", "DESK_TURN_URLS", "DESK_TURN_SECRET", "DESK_TURN_SECRET_FILE"):
        env.pop(key, None)
    for key in ("NO_PROXY", "no_proxy"):
        env[key] = ",".join(filter(None, [env.get(key, ""), "127.0.0.1", "localhost"]))
    if args.sdk:
        env["DESKSTREAM_CODEC_SDK"]=str(args.sdk.resolve())
        env["PATH"]=str(args.sdk.resolve() / "bin")+os.pathsep+env["PATH"]

    return env


class Process:
    def __init__(self, stack, name, args, work, env):
        self.name = name
        self.last = {}
        self.log_path = work / (name + ".stderr.log")
        self.views = work / (name + ".views.jsonl")
        self.output = queue.Queue()
        error_log = stack.enter_context(self.log_path.open("wb"))
        self.proc = subprocess.Popen(
            [str(value) for value in args], cwd=work, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=error_log,
            text=True, encoding="utf-8", errors="replace", bufsize=1,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        stack.callback(self.stop)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.proc.stdout:
            self.output.put(line.rstrip("\r\n"))
        self.output.put(None)

    def line(self, timeout=6):
        try:
            line = self.output.get(timeout=timeout)
        except queue.Empty as exc:
            raise TimeoutError(f"{self.name} timed out waiting for stdout") from exc
        if line is None:
            raise RuntimeError(f"{self.name} exited, status {self.proc.poll()}")
        return line

    def send(self, cmd, **fields):
        self.proc.stdin.write(json.dumps({"cmd": cmd, **fields}, ensure_ascii=True) + "\n")
        self.proc.stdin.flush()

    def inspect(self):
        self.send("inspect")
        message = json.loads(self.line())
        if message.get("type") != "view":
            raise RuntimeError(f"{self.name} console returned {message!r}")
        self.last = message["view"]
        summary = {k: self.last.get(k) for k in (
            "signed", "online", "allow", "device", "host", "session", "channel", "width",
            "height", "rendered", "secure", "transfer", "status", "lab_clipboard",
            "control_ready", "screen",
        )}
        with self.views.open("a", encoding="utf-8") as f:
            f.write(json.dumps(summary, ensure_ascii=False) + "\n")
        return self.last

    def until(self, description, predicate, timeout=35):
        def probe():
            view = self.inspect()
            return view if predicate(view) else None
        return wait_for(f"{self.name}: {description}", probe, timeout)

    def stop(self):
        if self.proc.poll() is None:
            if not self.name.startswith("signal"):
                try:
                    self.send("quit")
                    self.proc.wait(timeout=6)
                except (OSError, subprocess.TimeoutExpired):
                    pass
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait(timeout=6)
        self.proc.stdin.close()
        self.proc.stdout.close()


def copy_or_link(source, destination):
    try:
        os.link(source, destination)
    except OSError:
        shutil.copy2(source, destination)


def assert_same_file(expected, actual):
    expected_hash = hashlib.sha256(expected.read_bytes()).hexdigest()
    actual_hash = hashlib.sha256(actual.read_bytes()).hexdigest()
    if expected_hash != actual_hash or expected.stat().st_size != actual.stat().st_size:
        raise AssertionError(f"file integrity mismatch: {expected.name}")
    return {"bytes": expected.stat().st_size, "sha256": actual_hash}


def require(value, description):
    if not value:
        raise AssertionError(description)


def verify_resize_drag(viewer, host):
    """Send a resize gesture to the isolated host and check both button boundaries."""

    def point(x, y):
        return {"op": "point", "x": x, "y": y}

    start = [0.25, 0.5]
    end = [0.75, 0.5]
    hover = [0.125, 0.25]
    before = host.inspect().get("lab_pointer") or {"presses": 0, "releases": 0}
    events = [point(*start), {"op": "button", "button": "left", "down": True}]
    events.extend(point(start[0] + (end[0] - start[0]) * i / 256, end[1]) for i in range(1, 257))
    events.extend([{"op": "button", "button": "left", "down": False}, point(*hover),
                   {"op": "wheel", "dx": 0, "dy": 120}])
    wire = "".join(json.dumps({"cmd": "remote", "payload": event}) + "\n" for event in events)
    viewer.proc.stdin.write(wire)
    viewer.proc.stdin.flush()

    def gesture_finished(view):
        state = view.get("lab_pointer") or {}
        return (view["status"] == "单机输入测试 · wheel" and state.get("position") == hover
                and state.get("releases", 0) > before["releases"])

    observed = host.until("final hover and release reached isolated host", gesture_finished, timeout=8)["lab_pointer"]
    require(observed["presses"] == before["presses"] + 1 and
            observed["releases"] == before["releases"] + 1, "unexpected number of left-button transitions")
    require(observed["pressed_at"] == start, "button-down did not preserve its starting coordinate")
    require(observed["released_at"] == end, "button-up lost the last drag coordinate")
    require(not observed["left_held"], "button remained held after moving away")
    return {"drag_positions_submitted": 256, "pressed_at": observed["pressed_at"],
            "released_at": observed["released_at"], "hover_after_release": observed["position"],
            "left_held_after_hover": observed["left_held"]}


def input_benchmark(viewer, host):
    """Replay positions accumulated while a viewer is busy, then observe its next discrete input."""
    conditions = {}
    for count in (0, 32, 256):
        moves = "".join(json.dumps({"cmd": "remote", "payload": {
            "op": "point", "x": (i % 97) / 96, "y": (i % 53) / 52,
        }}) + "\n" for i in range(count))
        samples = []
        for attempt in range(32):
            payload = ({"op": "key", "vk": 65, "down": False} if attempt % 2 == 0
                       else {"op": "wheel", "dx": 0, "dy": 120})
            marker = "单机输入测试 · " + payload["op"]
            assert host.inspect()["status"] != marker
            barrier = json.dumps({"cmd": "remote", "payload": payload}) + "\n"
            start = time.perf_counter()
            viewer.proc.stdin.write(moves + barrier)
            viewer.proc.stdin.flush()
            wait_for("burst reached isolated host input handler",
                     lambda: host.inspect()["status"] == marker, 8, 0.001)
            samples.append((time.perf_counter() - start) * 1000)
        samples.sort()
        conditions[str(count)] = {"samples": len(samples), "median_ms": round(samples[len(samples) // 2], 3),
                                  "p95_ms": round(samples[math.ceil(len(samples) * 0.95) - 1], 3)}
    return {"endpoint": "viewer console burst write to host lab input handler, including status polling",
            "preceding_pointer_events": conditions, "resize_gesture": verify_resize_drag(viewer, host)}


def check_pointer_feedback(viewer, host, expected):
    """Exercise the normal cursor protocol with real media and an isolated Windows input sink."""
    start = viewer.inspect()
    session = start["session"]
    require(start.get("cursor_shape") is None, "idle session unexpectedly started with local cursor feedback")
    frames_before = start["rendered"]
    shapes = set()
    active_samples = 0
    started = time.monotonic()
    moves = 0
    while time.monotonic() - started < 3:
        x = 0.25 if moves % 2 == 0 else 0.75
        viewer.send("remote", payload={"op": "point", "x": x, "y": 0.5})
        moves += 1
        sample = viewer.inspect()
        require(sample["session"] == session and sample["control_ready"], "session lost during movement")
        shape = sample.get("cursor_shape")
        if shape is not None:
            shapes.add(shape)
            active_samples += 1
        time.sleep(0.015)
    last_point = [0.125, 0.375]
    viewer.send("remote", payload={"op": "point", "x": last_point[0], "y": last_point[1]})
    last_move = time.monotonic()
    delivered = host.until("host applied final isolated pointer position",
                           lambda h: (h.get("lab_pointer") or {}).get("position") == last_point, 3)
    require(delivered["session"] == session, "host changed session during movement")
    require(shapes == ({"arrow"} if expected == "negotiated" else set()),
            f"unexpected cursor shapes while moving ({expected}): {shapes}")
    if expected == "negotiated":
        require(active_samples >= 2 and sample.get("cursor_shape") == "arrow",
                "cursor feedback did not persist during continuous movement")
    idle = viewer.until("continued decoded video and cleared local cursor after movement", lambda v:
                        v["session"] == session and v["control_ready"] and v.get("cursor_shape") is None
                        and v["rendered"] > frames_before and v["stats"].get("decoded_frames", 0) > 0, 8)
    return {"expected": expected, "initial_shape": start.get("cursor_shape"), "moving_shapes": sorted(shapes),
            "idle_shape": idle.get("cursor_shape"), "submitted_moves": moves + 1,
            "active_samples": active_samples,
            "elapsed_until_idle_observed_ms": round((time.monotonic() - last_move) * 1000),
            "sink": "headless decoded-frame delivery", "frames_before": frames_before,
            "frames_after": idle["rendered"], "decoder": idle["stats"]["decoder"],
            "resize_gesture": verify_resize_drag(viewer, host)}


def check_bitrate(viewer, host, connect, pair):
    """Verify the signaled request, the host encoder and the viewer's confirmation on real media."""
    legacy_host = pair == "legacy-host"
    legacy_viewer = pair == "legacy-viewer"

    def applied(kbps):
        before = viewer.inspect()
        requested_rates = (kbps, None) if legacy_viewer and kbps == 30_000 else (kbps,)

        def host_applied(view):
            stats = view.get("stats") or {}
            limits = stats.get("video_limits") or {}
            requested = (limits.get("requested") or {}).get("max_kbps")
            cap = limits.get("kbps") or 0
            expected_cap = min(288_000, kbps) if stats.get("encoder") == "libopenh264" else kbps
            return (requested in requested_rates and 0 < (limits.get("encoder_kbps") or 0) <= cap
                    and (0 < cap <= kbps if legacy_host else cap == expected_cap))

        stats = host.until(f"encoder accepted {kbps} kbps", host_applied)["stats"]
        limits = stats["video_limits"]
        # The peer can confirm a new ceiling before the running encoder consumes its next
        # bandwidth allocation. Sample both, including a network-limited target if it persists.
        first_encoder_kbps = limits["encoder_kbps"]
        deadline = time.monotonic() + 5
        while limits["encoder_kbps"] < limits["kbps"] and time.monotonic() < deadline:
            time.sleep(.2)
            view = host.inspect()
            require(view["session"] == before["session"] and host_applied(view),
                    "host changed session or lost the requested bitrate while encoding")
            stats = view["stats"]
            limits = stats["video_limits"]

        def viewer_confirmed(view):
            ack = (view.get("host_video") or {}).get("video_limits") or {}
            return (view["session"] == before["session"] and view["control_ready"]
                    and view["rendered"] > before["rendered"] and ack.get("kbps") == limits["kbps"]
                    and (ack.get("requested") or {}).get("max_kbps") in requested_rates)

        view = viewer.until(f"viewer received {kbps} kbps confirmation with progressing video", viewer_confirmed)
        return {"requested_kbps": (limits.get("requested") or {}).get("max_kbps"),
                "effective_kbps": limits["kbps"], "first_encoder_kbps": first_encoder_kbps,
                "encoder_kbps": limits["encoder_kbps"],
                "confirmed_kbps": view["host_video"]["video_limits"]["kbps"], "encoder": stats["encoder"],
                "decoded_frames": view["rendered"]}

    def change(kbps):
        viewer.send("set_bitrate", kbps=kbps)
        return applied(kbps)

    first = viewer.inspect()
    if not legacy_viewer:
        require(first.get("max_video_kbps") == (None if legacy_host else 500_000),
                "unexpected peer bitrate capability")
        require(first["video_limits"]["max_kbps"] == 30_000, "fresh viewer preference is not 30 Mbps")
    report = {"pair": pair, "default": applied(30_000)}
    report["custom"] = change(37_000)
    if not legacy_host and not legacy_viewer:
        report["adjacent_custom"] = change(38_000)
        report["minimum"] = change(1_000)
        report["maximum"] = change(500_000)
        # Include exact round trips where a slider value equals a preset, as well as a non-preset value.
        report["preset"] = change(14_000)
        change(37_000)
    viewer.send("end")
    for p in (viewer, host):
        p.until("bitrate test ended first session", lambda v: not v["session"] and not v["channel"])
    reconnected = connect()
    require(reconnected["session"] != first["session"], "reconnect must start a new session")
    report["restored_after_reconnect"] = applied(37_000)
    return report


def run(args, work, processes):
    bin_dir = args.bin_dir.resolve()
    client = bin_dir / "desk-client.exe"
    signal = (args.signal or bin_dir / "desk-signal.exe").resolve()
    media = (args.media or bin_dir / "desk-media.exe").resolve()
    for path in (client, signal, media):
        if not path.is_file():
            raise FileNotFoundError(path)
    if media.parent != client.parent:
        bindir = work / "executables"
        bindir.mkdir()
        copy_or_link(client, bindir / client.name)
        copy_or_link(media, bindir / "desk-media.exe")
        client = bindir / client.name
    env = runtime_environment(args, client.parent)
    signaling_env = env.copy()
    if args.turn_url:
        signaling_env.update(DESK_TURN_URLS=args.turn_url,
                             DESK_TURN_SECRET_FILE=str(args.turn_secret_file.resolve()))
    user = "session-test"
    password = secrets.token_urlsafe(24)
    signal_args = [signal, "--db", work / "signal.sqlite"]
    subprocess.run([*signal_args, "user", "add", user], input=password + "\n", check=True,
                   capture_output=True, env=env, encoding="utf-8", timeout=15)
    report = {}
    with ExitStack() as stack:
        def start(name, argv):
            process = Process(stack, name, argv, work, signaling_env if name.startswith("signal") else env)
            processes.append(process)
            return process

        server = start("signal", [*signal_args, "serve", "--listen", "127.0.0.1:0"])
        match = re.fullmatch(r"desk-signal listening on (127\.0\.0\.1:\d+)", server.line(10))
        require(match, "signal did not bind an ephemeral loopback port")
        url = "http://" + match.group(1)

        def login(name):
            executable = args.host_bin_dir.resolve() / "desk-client.exe" if name == "host" and args.host_bin_dir else client
            p = start(name, [executable, "--console", "--lab", "--profile", work / name])
            require(json.loads(p.line(12)).get("type") == "ready", "expected ready event")
            p.until("lab isolation active", lambda v: "lab_clipboard" in v)
            p.send("login", server=url, user=user, password=password, name=name)
            v = p.until("account enrolled, WebSocket online", lambda v: v["signed"] and v["online"] and v["device"])
            return p, v["device"]

        host, host_id = login("host")
        viewer, viewer_id = login("viewer")
        if args.software_host:
            host.send("software_video", enabled=True)
            host.until("host is configured for software encoding", lambda v: v["force_software"])
        if args.turn_url:
            for peer in (host, viewer):
                peer.send("relay", enabled=True)
                peer.until("relay-only preference recorded", lambda v: v["relay"])
        require(host_id != viewer_id, "profiles must have different device identities")
        viewer.send("refresh")
        viewer.until("host listed", lambda v: any(d["id"] == host_id for d in v["devices"]))
        require(not host.inspect()["allow"], "fresh host unexpectedly enabled")
        viewer.send("connect", id=host_id)
        viewer.until("disabled owner rejected session", lambda v: not v["session"] and "rejected" in v["status"])
        host.send("allow", enabled=True)
        host.until("owner enabled host", lambda v: v["allow"])

        def connect():
            viewer.send("connect", id=host_id)
            v = viewer.until("authorized controls and decoded video and audio", lambda v: v["channel"] and v["control_ready"] and not v["host"]
                and v["rendered"] >= 3 and v["width"] > 0 and v["height"] > 0
                and v["stats"].get("audio_buffers", 0) > 0, 50)
            host.until("host data channel is open in the viewer's active session",
                       lambda h: h["host"] and h["channel"] and h["session"] == v["session"], 50)
            require(v.get("last_controlled") == host_id, "confirmed viewer did not remember the controlled device")
            routes = ("relay",) if args.turn_url else ("direct", "lan")
            require(v["stats"].get("path") in routes, f"expected selected ICE path in {routes}")
            def native_control(stats):
                return stats.get("backend") == "libwebrtc" and stats.get("control_transport") == "kcp-rs"
            require(native_control(v["stats"]), "viewer did not negotiate native WebRTC and KCP/RS")
            host.until("host negotiated native WebRTC and KCP/RS", lambda view: native_control(view.get("stats") or {}))
            return v

        picture = connect()
        if args.input_benchmark or args.check_pointer_feedback or args.check_bitrate or args.check_connection_stats:
            report.update(path=picture["stats"]["path"], backend=picture["stats"]["backend"],
                          control_transport=picture["stats"]["control_transport"])
            if args.check_connection_stats:
                path = "relay" if args.turn_url else "direct"
                transport = "TLS" if (args.turn_url or "").startswith("turns:") else (
                    "TCP" if "transport=tcp" in (args.turn_url or "") else "UDP")
                def measured(view):
                    stats = view.get("stats") or {}
                    return (stats.get("ice_path") == path and stats.get("ice_protocol") == transport
                            and (stats.get("video_kbps") or 0) > 0 and (stats.get("fps") or 0) > 0
                            and (stats.get("rtt_ms") or 0) > 0 and stats.get("video_loss_pct") is not None)
                sample = viewer.until("measured video and selected ICE transport", measured)["stats"]
                report["connection_overlay"] = {k: sample[k] for k in (
                    "ice_path", "ice_protocol", "video_kbps", "fps", "rtt_ms", "video_loss_pct", "width", "height")}
            if args.check_pointer_feedback:
                report["pointer_feedback"] = check_pointer_feedback(viewer, host, args.check_pointer_feedback)
            if args.input_benchmark:
                report["input"] = input_benchmark(viewer, host)
            if args.check_bitrate:
                report["bitrate"] = check_bitrate(viewer, host, connect, args.check_bitrate)
                if args.software_host:
                    require(report["bitrate"]["maximum"]["encoder"] == "libopenh264",
                            "software-host verification did not exercise the software encoder")
            viewer.send("end")
            host.until("ended session cleared lab gesture state", lambda v: not v["session"] and "lab_pointer" not in v)
            viewer.until("disconnected viewer released cursor shape", lambda v: not v["session"] and v.get("cursor_shape") is None)
            return report
        def check_video_limits():
            def applied(view):
                stats = view.get("stats") or {}
                actual = stats.get("video_limits") or {}
                return (actual.get("fps") == 30 and actual.get("kbps") == 2000 and
                        0 < (actual.get("encoder_kbps") or 0) <= 2000 and
                        0 < (stats.get("capture_fps") or 0) <= 30.1)
            measured = host.until("capture caps and live H.264 encoder obey the two ceilings", applied)
            delivered = viewer.until("decoded frames and measured decoder latency under ceiling",
                lambda v: (v.get("stats") or {}).get("decode_ms") is not None and (v["stats"].get("rtt_ms") or 0) > 0 and v["rendered"] > 3
                and (0 if args.turn_url else 10) < v["stats"].get("fps", 0) <= 33 and ((v.get("host_video") or {}).get("video_limits") or {}).get("fps") == 30)
            return {"host": measured["stats"]["video_limits"], "capture_fps": measured["stats"]["capture_fps"],
                    "sink_fps": delivered["stats"]["fps"], "decoder_ms": delivered["stats"]["decode_ms"],
                    "rtt_ms": delivered["stats"].get("rtt_ms"), "jitter_ms": delivered["stats"].get("video_jitter_ms")}
        report["media"] = {k: picture["stats"].get(k) for k in ("width", "height", "frames", "audio_buffers", "path", "backend", "control_transport")}
        if args.check_device_quality:
            viewer.send("remote", payload={"op": "quality", "profile": "low"})
            viewer.until("selected per-device quality", lambda v: v["quality"] == "low" and 0 < v["height"] <= 720)
        if args.check_session_center:
            if not args.turn_url and not (picture.get("host_video") or {}).get("compatibility"):
                def wait_rate(screen, rate):
                    return viewer.until(f"{screen} applies {rate} fps", lambda v:
                        v["control_ready"] and v["screen"] == screen and
                        (v.get("video_limits") or {}).get("max_fps") == rate and
                        ((v.get("host_video") or {}).get("video_limits") or {}).get("fps") == rate, 30)
                wait_rate("loopback-test", 60)
                viewer.send("set_frame_rate", fps=120)
                wait_rate("loopback-test", 120)
                viewer.send("remote", payload={"op": "monitor", "device": "loopback-test-60hz"})
                wait_rate("loopback-test-60hz", 60)
                viewer.send("remote", payload={"op": "monitor", "device": "loopback-test"})
                picture = wait_rate("loopback-test", 120)
                report["display_rate_switch_fps"] = [60, 120, 60, 120]
            viewer.send("set_frame_rate", fps=30)
            viewer.send("set_bitrate", kbps=2000)
            report["independent_video_limits"] = check_video_limits()
        switched = []
        for target in ("loopback-test-60hz", "loopback-test"):
            previous = viewer.until("current connected display", lambda v: v["control_ready"] and v["channel"])
            switch_start = time.monotonic()
            viewer.send("remote", payload={"op": "monitor", "device": target})
            picture = viewer.until("same authorized session presents the selected display",
                lambda v: v["session"] == previous["session"] and v["channel"] and v["control_ready"]
                and v["rendered"] > previous["rendered"] and v["screen"] == target, 15)
            switched.append(round((time.monotonic()-switch_start)*1000))
        report["same_session_monitor_switch_ms"] = switched
        if args.check_device_quality:
            viewer.until("fresh session restored saved device quality", lambda v: v["quality"] == "low" and 0 < v["height"] <= 720)
            report["restored_device_quality"] = True
        if args.check_session_center:
            report["restored_video_limits"] = check_video_limits()
        viewer.send("remote", payload={"op": "key", "vk": 65, "down": True})
        host.until("authorized key received in isolated input sink", lambda v: "单机输入测试" in v["status"] and "key" in v["status"])
        viewer.send("remote", payload={"op": "key", "vk": 65, "down": False})

        for sender, receiver, text in (
            (viewer, host, "控制端剪贴板\r\n第二行🙂"),
            (host, viewer, "主机回传\n汉字、かな、emoji 🌏"),
        ):
            sender.send("lab_clipboard", text=text)
            receiver.until("Unicode clipboard delivered", lambda v: v.get("lab_clipboard") == text)
        report["clipboard_directions"] = 2

        destinations = [work / "host/Received", work / "viewer/Received"]
        sources = [work / "控制端数据.bin", work / "主机数据.bin"]
        for i, path in enumerate(sources):
            path.write_bytes(os.urandom(CHUNK * (36 + 3 * i) + 173))
        if args.check_session_center:
            queued = work / "排队的第二个文件.bin"
            queued.write_bytes(os.urandom(CHUNK * 4 + 3))
            viewer.send("queue_files", paths=[str(sources[0]), str(queued)])
        else:
            viewer.send("file", path=str(sources[0]))
        host.send("file", path=str(sources[1]))
        files = [directory / source.name for directory, source in zip(destinations, sources)]
        if args.turn_url:
            # Measure delivery to the isolated host input handler; display latency is a separate metric.
            wait_for("transfer created a partial file", lambda: any(destinations[0].rglob(".desk-*.part")))
            samples = []
            for i in range(20):
                payload = {"op": "point", "x": 0.5, "y": 0.5} if i % 2 else {"op": "wheel", "dx": 0, "dy": 120}
                sent_at = time.perf_counter_ns()
                viewer.send("remote", payload=payload)
                want = "单机输入测试 · " + payload["op"]
                wait_for("input observed during file transfer", lambda: host.inspect()["status"] == want, 8, 0.01)
                samples.append(round((time.perf_counter_ns() - sent_at) / 1_000_000, 2))
            require(any(not f.exists() for f in files), "file fixture finished before the input samples")
            report["input_during_transfer"] = {
                "endpoints": "viewer console command to host isolated input handler, including polling",
                "samples_ms": samples, "p95_ms": sorted(samples)[math.ceil(0.95 * len(samples)) - 1],
            }
        wait_for("two overlapping multichunk file transfers completed", lambda: all(f.is_file() for f in files), 45)
        if args.check_session_center:
            waiter = destinations[0] / queued.name
            wait_for("queued second file completed", waiter.is_file, 45)
            require(waiter.read_bytes() == queued.read_bytes(), "queued file bytes mismatch")
            viewer.until("batch history records both confirmations", lambda v:
                         all(any(name in item for item in v["recent_files"]) for name in [sources[0].name, queued.name]))
            report["verified_batch_files"] = 2
        report["files"] = [assert_same_file(src, dst) for src, dst in zip(sources, files)]
        require(not any(work.rglob("*.part")), "partial file remained after completed transfers")
        # Drop the connection mid-file. Retrying the same file starts at byte zero after reauthorization.
        retry_file = work / "重新发送.bin"
        retry_file.write_bytes(os.urandom(CHUNK * (48 if args.turn_url else 512) + 31))
        received_retry = destinations[0] / retry_file.name
        viewer.send("file", path=str(retry_file))
        wait_for("retry fixture is in flight", lambda: any(destinations[0].rglob(".desk-*.part")), 12, 0.01)
        lost = time.monotonic()
        server.stop()
        for peer in (host, viewer):
            peer.until("lost signaling and closed media", lambda v: not v["online"] and not v["session"], 5)
        address = match.group(1)
        restarted = start("signal-restarted", [*signal_args, "serve", "--listen", address])
        require(restarted.line(5) == "desk-signal listening on " + address, "failed to restart signaling")
        h = host.until("owner accepted a fresh authorized session", lambda v: v["channel"]
            and v["session"] and v["session"] != picture["session"], 18)
        v = viewer.until("automatic redial decoded new media", lambda v: v["channel"]
            and v["session"] == h["session"] and v["rendered"] >= 3, 15)
        report["automatic_reconnect_seconds"] = round(time.monotonic() - lost, 2)
        require(not received_retry.exists() and not any(destinations[0].rglob("*.part")),
                "disconnected transfer exposed a final file or left a staging file")
        viewer.send("file", path=str(retry_file))
        wait_for("user retransmission completed", received_retry.is_file, 60)
        report["retried_file"] = assert_same_file(retry_file, received_retry)
        viewer.send("end")
        for peer in (host, viewer):
            peer.until("explicit session ended", lambda v: not v["session"] and not v["channel"])

        connect()
        large = work / "interrupted.bin"
        with large.open("wb") as f:
            f.truncate(32 * 1024 * 1024)
        viewer.send("file", path=str(large))
        wait_for("interrupted transfer started", lambda: any(destinations[0].rglob(".desk-*.part")), 20, 0.01)
        viewer.send("cancel_files")
        wait_for("manual cancellation cleaned staging", lambda: not any(destinations[0].rglob("*.part")))
        require(not (destinations[0] / large.name).exists(), "cancelled file was published")
        report["manual_cancel"] = True
        viewer.send("file", path=str(large))
        wait_for("transfer started again before revocation", lambda: any(destinations[0].rglob(".desk-*.part")), 20, 0.01)
        viewer.send("revoke", id=host_id)
        viewer.until("live session revoked", lambda v: not v["session"] and not v["channel"]
            and all(d["id"] != host_id for d in v["devices"]))
        host.until("revoked endpoint offline", lambda v: not v["online"] and not v["channel"])
        wait_for("temporary received files cleaned on revocation", lambda: not any(work.rglob("*.part")))
        require(not (destinations[0] / large.name).exists(), "revocation did not interrupt unfinished file")
        viewer.send("connect", id=host_id)
        viewer.until("revoked host unavailable", lambda v: not v["session"] and "unavailable" in v["status"])
        report["rejected_while_disabled"] = True
        report["explicit_disconnect"] = True
        report["revoked_during_transfer"] = True
        report["revoked_connection_denied"] = True
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    parser.add_argument("--host-bin-dir", type=Path, help="Use this installed client and its media worker for the host only")
    parser.add_argument("--signal", type=Path, help="desk-signal.exe if built separately")
    parser.add_argument("--media", type=Path, help="desk-media.exe if built separately")
    parser.add_argument("--sdk", type=Path, help="Native codec SDK, for testing standalone build outputs")
    parser.add_argument("--report", type=Path, help="optional JSON evidence file")
    parser.add_argument("--check-device-quality", action="store_true", help="Select 720p and verify it is restored after a new session")
    parser.add_argument("--check-session-center", action="store_true", help="Check actual encoder limits, measured decode latency and queued transfers")
    parser.add_argument("--input-benchmark", action="store_true", help="Measure discrete input behind pointer bursts in an isolated direct session")
    parser.add_argument("--check-pointer-feedback", choices=("negotiated", "legacy"),
                        help="Verify cursor feedback and drag ordering, including fallback with an older peer")
    parser.add_argument("--check-bitrate", choices=("new", "legacy-host", "legacy-viewer"),
                        help="Check default, custom and persisted bitrates against the remote encoder over WebRTC")
    parser.add_argument("--check-connection-stats", action="store_true",
                        help="Verify live connection overlay measurements and the nominated transport")
    parser.add_argument("--software-host", action="store_true",
                        help="Use the host software encoder for the new-peer bitrate check")
    parser.add_argument("--turn-url", help="force both endpoints to use this dedicated test TURN server")
    parser.add_argument("--turn-secret-file", type=Path, help="coturn REST shared secret file; only the signaling server receives its path")
    args = parser.parse_args()
    if args.software_host and args.check_bitrate != "new":
        parser.error("--software-host requires --check-bitrate new")
    if bool(args.turn_url) != bool(args.turn_secret_file):
        parser.error("--turn-url and --turn-secret-file must be supplied together")
    if os.name != "nt":
        parser.error("Windows 10 or 11 is required")
    work = Path(tempfile.mkdtemp(prefix="DeskStream-session-"))
    processes = []
    try:
        report = run(args, work, processes)
    except Exception:
        print(f"Failed session fixture and logs: {work}", file=sys.stderr)
        for p in processes:
            print(f"--- {p.name} status={p.last.get('status')} transfer={p.last.get('transfer')}", file=sys.stderr)
            if p.log_path.exists():
                with p.log_path.open("rb") as f:
                    f.seek(max(0, p.log_path.stat().st_size - 4500))
                    print(f.read().decode("utf-8", errors="replace"), file=sys.stderr)
        raise
    else:
        output = json.dumps(report, indent=2, ensure_ascii=False)
        print(output)
        if args.report:
            args.report.parent.mkdir(parents=True, exist_ok=True)
            args.report.write_text(output + "\n", encoding="utf-8")
        shutil.rmtree(work)


if __name__ == "__main__":
    main()


