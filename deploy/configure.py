"""Create private Linux Compose configuration for one public IPv4 host."""
import argparse
import ipaddress
from pathlib import Path
import re
import secrets
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("domain", help="DNS name for HTTPS and ICE")
    parser.add_argument("public_ip", type=ipaddress.IPv4Address)
    parser.add_argument("--bind-ip", type=ipaddress.IPv4Address, help="local NIC address behind one-to-one NAT")
    args = parser.parse_args()
    labels = args.domain.split(".")
    if len(labels) < 2 or len(args.domain) > 253 or any(
        not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?", label) for label in labels
    ):
        parser.error("use a fully qualified DNS name")
    bind = args.bind_ip or args.public_ip
    root = Path(__file__).resolve().parent
    dest = root / "config"
    if dest.exists():
        parser.error("config already exists; preserve the current secret and edit the files directly")
    external = str(args.public_ip) if bind == args.public_ip else f"{args.public_ip}/{bind}"
    key = secrets.token_hex(32)
    settings = {
        "turn.secret": key + "\n",
        "signal.env": f"DESK_STUN_URLS=stun:{args.domain}:3478\n"
                      f"DESK_TURN_URLS=turn:{args.domain}:3478?transport=tcp\n"
                      "DESK_TURN_SECRET_FILE=/run/desk/turn.secret\n",
        "caddy.env": f"DESK_DOMAIN={args.domain}\n",
        "turnserver.conf": f"""listening-ip={bind}
relay-ip={bind}
external-ip={external}
realm={args.domain}
listening-port=3478
min-port=49160
max-port=49200
fingerprint
use-auth-secret
static-auth-secret={key}
user-quota=1
total-quota=96
max-bps=375000
bps-capacity=750000
no-tcp-relay
no-multicast-peers
no-tls
pidfile=/tmp/turnserver.pid
log-file=stdout
denied-peer-ip=0.0.0.0-0.255.255.255
denied-peer-ip=10.0.0.0-10.255.255.255
denied-peer-ip=100.64.0.0-100.127.255.255
denied-peer-ip=127.0.0.0-127.255.255.255
denied-peer-ip=169.254.0.0-169.254.255.255
denied-peer-ip=172.16.0.0-172.31.255.255
denied-peer-ip=192.168.0.0-192.168.255.255
denied-peer-ip=224.0.0.0-255.255.255.255
denied-peer-ip=::1
denied-peer-ip=fc00::-fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff
denied-peer-ip=fe80::-febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff
""",
    }
    # The parent is owner-only. Individual files must also be readable by non-root container UIDs.
    with tempfile.TemporaryDirectory(prefix=".desk-config-", dir=root) as tmp:
        stage = Path(tmp) / "config"
        stage.mkdir(mode=0o700)
        for name, contents in settings.items():
            path = stage / name
            path.write_text(contents, encoding="utf-8")
            path.chmod(0o444)
        stage.rename(dest)
    print(f"Created {dest} for {args.domain}")


if __name__ == "__main__":
    main()
