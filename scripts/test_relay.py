"""Run the two Windows clients and a temporary 6 Mbps coturn fixture inside WSL."""
import argparse
import ipaddress
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def serve(args):
    executable = args.turnserver or shutil.which("turnserver")
    if not executable:
        raise RuntimeError("Install coturn in the WSL distribution or specify --turnserver.")
    secret = sys.stdin.readline().strip()
    if len(secret) != 64 or any(c not in "0123456789abcdef" for c in secret):
        raise ValueError("invalid fixture secret")
    addresses = subprocess.check_output(["hostname", "-I"], text=True).split()
    ip = next(str(a) for value in addresses if (a := ipaddress.ip_address(value)).version == 4)
    with tempfile.TemporaryDirectory(prefix="deskstream-turn-") as tmp:
        directory = Path(tmp)
        with socket.socket() as sock:
            sock.bind((ip, 0))
            port = sock.getsockname()[1]
        config = directory / "turn.conf"
        config.write_text("\n".join([
            f"listening-ip={ip}", f"relay-ip={ip}", f"listening-port={port}",
            "min-port=54230", "max-port=54265", "max-bps=375000", "bps-capacity=750000",
            "user-quota=1", "realm=deskstream.test", "use-auth-secret",
            f"static-auth-secret={secret}", "no-tls", "no-dtls", "no-cli", "no-tcp-relay",
            "no-multicast-peers", f"allowed-peer-ip={ip}", "denied-peer-ip=0.0.0.0-255.255.255.255",
            "relay-threads=1", f"pidfile={directory / 'turn.pid'}", f"userdb={directory / 'turn.db'}",
            "log-file=stdout",
        ]) + "\n", encoding="ascii")
        config.chmod(0o600)
        env = os.environ.copy()
        if args.library_dir:
            env["LD_LIBRARY_PATH"] = args.library_dir
        with subprocess.Popen([executable, "-c", str(config)], env=env,
                              stdout=subprocess.DEVNULL, stderr=sys.stderr) as proc:
            try:
                time.sleep(0.6)
                if proc.poll() is not None:
                    raise RuntimeError("coturn could not start")
                print(f"{ip}:{port}", flush=True)
                sys.stdin.readline()
            finally:
                proc.terminate()
                try:
                    proc.wait(5)
                except subprocess.TimeoutExpired:
                    proc.kill()


def windows_test(args):
    cmd = ["wsl", "-d", args.distro, "--exec", "python3", "scripts/test_relay.py"]
    for name, value in [("--turnserver", args.turnserver), ("--library-dir", args.library_dir)]:
        if value:
            cmd += [name, value]
    with tempfile.TemporaryDirectory(prefix="deskstream-turn-key-") as tmp:
        key = secrets.token_hex(32)
        secret_file = Path(tmp) / "secret"
        secret_file.write_text(key, encoding="ascii")
        with subprocess.Popen(cmd, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True, encoding="ascii") as relay:
            try:
                relay.stdin.write(key + "\n")
                relay.stdin.flush()
                address = relay.stdout.readline().strip()
                if not address:
                    raise RuntimeError("WSL relay failed to start")
                run = [sys.executable, str(ROOT / "scripts/test_session.py"), "--bin-dir", str(args.bin_dir.resolve()),
                       "--turn-url", f"turn:{address}?transport=tcp", "--turn-secret-file", str(secret_file),
                       "--report", str(args.report.resolve())]
                if args.signal:
                    run += ["--signal", str(args.signal.resolve())]
                if args.check_connection_stats:
                    run.append("--check-connection-stats")
                subprocess.run(run, check=True)
            finally:
                relay.stdin.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--distro", default="Ubuntu")
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--report", type=Path, default=ROOT / "target/acceptance/session-relay-release.json")
    parser.add_argument("--signal", type=Path, help="separate Windows signaling test binary")
    parser.add_argument("--check-connection-stats", action="store_true", help="Check the viewer's TURN measurements")
    parser.add_argument("--turnserver", help="path to the coturn executable inside WSL")
    parser.add_argument("--library-dir", help="WSL library directory for a separately extracted coturn")
    options = parser.parse_args()
    if os.name == "nt":
        windows_test(options)
    else:
        serve(options)
