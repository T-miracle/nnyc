"""Verify Windows -> real WSL HTTPS/WSS, per-device TURN grants, two native media workers."""
import argparse
from contextlib import ExitStack
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import ssl
import sys
import tempfile
from urllib.parse import quote

from websockets.sync.client import connect

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "crates/media/tests"))
from test_session import runtime_environment
from loopback import main as run_workers

NAME = "deskstream.test"
PORT = 18443


def event(ws, expected):
    message = json.loads(ws.recv(timeout=8))
    if message["type"] != expected:
        raise RuntimeError(f"Expected {expected}, received {message['type']}")
    return message


def check(args):
    ctx = ssl.create_default_context(cafile=str(args.ca))
    address = args.connect_address or NAME

    def api(method, path, body=None, token=None):
        conn = http.client.HTTPSConnection(NAME, PORT, context=ctx, timeout=8)
        try:
            raw = socket.create_connection((address, PORT), timeout=8)
            conn.sock = ctx.wrap_socket(raw, server_hostname=NAME)
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = "Bearer " + token
            conn.request(method, path, body=json.dumps(body) if body is not None else None, headers=headers)
            response = conn.getresponse()
            if path == "/api/logout" and response.status == 401:
                # Revoking an enrolled device invalidates its bound session token.
                return None
            if not 200 <= response.status < 300:
                raise RuntimeError(f"{method} {path.split('?')[0]} returned HTTP {response.status}")
            data = response.read()
            return json.loads(data) if data else None
        finally:
            conn.close()

    if api("GET", "/healthz") != {"status": "ok"}:
        raise RuntimeError("Invalid HTTPS health response")
    media_path = args.media.resolve(strict=True)
    private_runtime = next((media_path.parent / name for name in ("gstreamer", "runtime")
                           if (media_path.parent / name / "bin").is_dir()), None)
    ws = {}
    ids = {}
    grants = {}
    forwarded = {kind: 0 for kind in ("offer", "answer", "host_candidate", "viewer_candidate")}
    with ExitStack() as stack:
        if private_runtime:
            # desk-client normally supplies private DLL/plugin paths before starting its media worker.
            # Use a clean plugin registry per test. Windows loads only from the bundle and the OS.
            registry = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="desk-rtc-registry-")))
            env = {k: v for k, v in os.environ.items() if not k.startswith(("GST_", "GSTREAMER"))}
            windows = Path(env["SYSTEMROOT"])
            scanner = private_runtime / "libexec/gstreamer-1.0/gst-plugin-scanner.exe"
            if not scanner.is_file():
                raise FileNotFoundError(scanner)
            env.update(PATH=os.pathsep.join(map(str, [private_runtime / "bin", windows / "System32", windows])),
                       GST_PLUGIN_SYSTEM_PATH_1_0=str(private_runtime / "lib/gstreamer-1.0"),
                       GST_PLUGIN_PATH_1_0="", GST_REGISTRY_1_0=str(registry / "plugins.bin"),
                       GST_PLUGIN_SCANNER_1_0=str(scanner))
        else:
            env = runtime_environment(args, media_path.parent)
        for role, kind in [("host", "host"), ("viewer", "client")]:
            token = api("POST", "/api/login", dict(username="vm-lab", password=args.password_file.read_text().strip()))["token"]
            stack.callback(api, "POST", "/api/logout", None, token)
            device = api("POST", "/api/devices", dict(name="relay-check-" + role, kind=kind), token)
            ids[role] = device["id"]
            stack.callback(api, "DELETE", "/api/devices/" + device["id"], None, token)
            proof = dict(device_id=device["id"], device_secret=device["secret"])
            ticket = api("POST", "/api/ws-ticket", proof, token)["ticket"]
            raw = stack.enter_context(socket.create_connection((address, PORT), timeout=8))
            ws[role] = stack.enter_context(connect(f"wss://{NAME}:{PORT}/api/ws?ticket={quote(ticket)}",
                                            ssl=ctx, sock=raw, proxy=None, close_timeout=2))
            if event(ws[role], "ready")["device_id"] != device["id"]:
                raise RuntimeError("WSS device identity mismatch")
        ws["viewer"].send(json.dumps(dict(type="connect", host_id=ids["host"])))
        session = event(ws["viewer"], "pending")["session_id"]
        if event(ws["host"], "request")["session_id"] != session:
            raise RuntimeError("Host authorization request mismatch")
        ws["host"].send(json.dumps(dict(type="accept", session_id=session)))
        for role in ("host", "viewer"):
            accepted = event(ws[role], "accepted")
            grant, = accepted["ice_servers"]
            if (accepted["session_id"] != session or
                    grant["urls"] != [f"turn:{NAME}:13478?transport=tcp"]):
                raise RuntimeError("Unexpected ICE grant")
            grants[role] = dict(grant, urls=[f"turn:{address}:13478?transport=tcp"])
        if grants["host"]["username"] == grants["viewer"]["username"]:
            raise RuntimeError("Both endpoint allocations received the same identity")

        def through_wss(sender, receiver, message):
            # The other worker is fed only the inbound payload returned by the Linux service.
            if message["type"] == "ice":
                data = dict(type="candidate", candidate=dict(candidate=message["candidate"],
                                                             sdpMLineIndex=message["mline"]))
            else:
                data = dict(type=message["kind"], sdp=message["sdp"])
            ws[sender].send(json.dumps(dict(type="signal", session_id=session, data=data)))
            reply = event(ws[receiver], "signal")
            wire = reply["data"]
            if reply["session_id"] != session or wire != data:
                raise RuntimeError("Linux WSS signal payload or session mismatch")
            if wire["type"] == "candidate":
                forwarded[sender + "_candidate"] += 1
                return dict(type="ice", mline=wire["candidate"]["sdpMLineIndex"],
                            candidate=wire["candidate"]["candidate"])
            forwarded[wire["type"]] += 1
            return dict(type="sdp", kind=wire["type"], sdp=wire["sdp"])

        argv = [str(media_path), "--seconds", "3"]
        if args.path == "relay":
            argv.append("--turn")
        media = run_workers(argv, worker_env=env, ice_by_role=grants, forward_signal=through_wss)
        if not all(forwarded.values()):
            raise RuntimeError(f"Incomplete WSS negotiation: {forwarded}")
        ws["viewer"].send(json.dumps(dict(type="end", session_id=session)))
        event(ws["host"], "ended")
    return dict(https=True, requested_path=args.path, wss_approved_devices=2, wss_negotiation=forwarded,
                separate_turn_usernames=True, tcp_destination="WSL NAT address override" if args.connect_address else NAME,
                source="Windows test generators", private_runtime=bool(private_runtime),
                media_sha256=hashlib.sha256(media_path.read_bytes()).hexdigest(),
                media=media, test_devices_removed=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--ca", required=True, type=Path)
    p.add_argument("--password-file", required=True, type=Path)
    p.add_argument("--connect-address", help="Optional WSL NAT IP to test before private switch setup")
    p.add_argument("--path", choices=["relay", "direct"], default="relay", help="Use TURN-only or host-only candidates")
    p.add_argument("--media", type=Path, default=ROOT / "target/release/desk-media.exe")
    p.add_argument("--sdk", type=Path)
    p.add_argument("--report", type=Path)
    args = p.parse_args()
    record = json.dumps(check(args), ensure_ascii=False, indent=2)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(record + "\n", encoding="utf-8")
    print(record)
