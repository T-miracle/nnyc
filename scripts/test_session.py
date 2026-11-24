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
    env.setdefault("GST_DEBUG", "2")
    if not args.sdk and any((bin_dir / name / "bin").is_dir() for name in ("gstreamer", "runtime")):
        return env
    env["DESK_SESSION_TEST_ENV_SCRIPT"] = str(ROOT / "crates/media/env.ps1")
    if args.sdk:
        env["DESK_SESSION_TEST_SDK"] = str(args.sdk.resolve())
    # The project's script is the single source of truth for SDK discovery.
    command = (
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n"
        ". $env:DESK_SESSION_TEST_ENV_SCRIPT -Sdk $env:DESK_SESSION_TEST_SDK\n"
        "@{Path=$env:Path; GSTREAMER_1_0_ROOT_MSVC_X86_64=$env:GSTREAMER_1_0_ROOT_MSVC_X86_64} "
        "| ConvertTo-Json -Compress"
    )
    result = subprocess.run(
        [shutil.which("pwsh") or "powershell", "-NoProfile", "-NonInteractive", "-Command", command],
        check=True, capture_output=True, env=env, encoding="utf-8", timeout=25,
    )
    data = json.loads(result.stdout)
    env["PATH"] = data["Path"]
    env["GSTREAMER_1_0_ROOT_MSVC_X86_64"] = data["GSTREAMER_1_0_ROOT_MSVC_X86_64"]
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
            p = start(name, [client, "--console", "--lab", "--profile", work / name])
            require(json.loads(p.line(12)).get("type") == "ready", "expected ready event")
            p.until("lab isolation active", lambda v: "lab_clipboard" in v)
            p.send("login", server=url, user=user, password=password, name=name)
            v = p.until("account enrolled, WebSocket online", lambda v: v["signed"] and v["online"] and v["device"])
            return p, v["device"]

        host, host_id = login("host")
        viewer, viewer_id = login("viewer")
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
            h = host.until("host data channel open", lambda v: v["host"] and v["channel"], 50)
            v = viewer.until("decoded video and audio", lambda v: v["channel"] and not v["host"]
                and v["rendered"] >= 3 and v["width"] > 0 and v["height"] > 0
                and v["stats"].get("audio_buffers", 0) > 0, 50)
            require(h["session"] == v["session"], "reported active session mismatch")
            routes = ("relay",) if args.turn_url else ("direct", "lan")
            require(v["stats"].get("path") in routes, f"expected selected ICE path in {routes}")
            return v

        picture = connect()
        report["media"] = {k: picture["stats"].get(k) for k in ("width", "height", "frames", "audio_buffers", "path")}
        viewer.send("remote", payload={"op": "monitor", "device": "loopback-test"})
        picture = viewer.until("screen switch establishes a new authorized session and fresh decoded frames",
                               lambda v: v["channel"] and v["control_ready"] and v["rendered"] >= 3 and bool(v["session"])
                               and v["session"] != picture["session"] and v["screen"] == "loopback-test", 25)
        report["fresh_decoder_after_screen_switch"] = True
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
    parser.add_argument("--signal", type=Path, help="desk-signal.exe if built separately")
    parser.add_argument("--media", type=Path, help="desk-media.exe if built separately")
    parser.add_argument("--sdk", type=Path, help="GStreamer MSVC SDK, auto-detected by crates/media/env.ps1")
    parser.add_argument("--report", type=Path, help="optional JSON evidence file")
    parser.add_argument("--turn-url", help="force both endpoints to use this dedicated test TURN server")
    parser.add_argument("--turn-secret-file", type=Path, help="coturn REST shared secret file; only the signaling server receives its path")
    args = parser.parse_args()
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


