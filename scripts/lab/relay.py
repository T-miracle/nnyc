"""Run one private Ubuntu/WSL2 signal, HTTPS and TURN instance for the Windows lab."""
import argparse
import fcntl
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import sqlite3
import subprocess
import tarfile
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]
STATE = Path.home() / ".local/share/deskstream-vm-lab"
TOOLS = STATE / "tools"
NAME = "deskstream.test"
ACCOUNT = "vm-lab"
HTTPS = 18443
TURN = 13478
SIGNAL = 18781


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def wsl_address():
    routes = json.loads(subprocess.check_output(["ip", "-j", "-4", "route", "get", "1.1.1.1"]))
    address = ipaddress.IPv4Address(routes[0]["prefsrc"])
    if not address.is_private or address.is_loopback:
        raise ValueError("Expected a private WSL2 NAT interface")
    return str(address)


def provision_tools(prefix):
    """Extract Ubuntu packages without installing or starting system-wide daemons."""
    if prefix:
        shutil.copytree(prefix / "usr/bin", TOOLS / "usr/bin", dirs_exist_ok=True)
        lib = prefix / "usr/lib/x86_64-linux-gnu"
        if lib.exists():
            shutil.copytree(lib, TOOLS / "usr/lib/x86_64-linux-gnu", symlinks=True, dirs_exist_ok=True)
    elif not all(binary(name) for name in ("caddy", "turnserver")):
        packages = ["caddy", "coturn"]
        # These runtime dependencies can be absent from minimal Ubuntu 24.04 images.
        depends = subprocess.check_output(["apt-cache", "depends", "coturn"], text=True)
        for line in depends.splitlines():
            if line.strip().startswith("Depends: lib"):
                package = line.split()[-1]
                installed = subprocess.run(["dpkg-query", "-W", "-f=${db:Status-Abbrev}", package],
                                           capture_output=True, text=True)
                if not installed.stdout.startswith("ii"):
                    packages.append(package)
        with tempfile.TemporaryDirectory(dir=STATE) as directory:
            run("apt-get", "download", *packages, cwd=directory)
            for deb in sorted(Path(directory).glob("*.deb")):
                run("dpkg-deb", "-x", deb, TOOLS)
    for name in ("caddy", "turnserver"):
        if not binary(name):
            raise FileNotFoundError(name)
    linked = subprocess.check_output(["ldd", binary("turnserver")], env=tool_env(), text=True)
    if "not found" in linked:
        raise RuntimeError("The coturn binary lacks runtime libraries:\n" + linked)


def binary(name):
    local = TOOLS / "usr/bin" / name
    return str(local) if local.is_file() else shutil.which(name)


def tool_env():
    return dict(os.environ, LD_LIBRARY_PATH=str(TOOLS / "usr/lib/x86_64-linux-gnu"))


def certificates():
    """Only the server key survives issuance. The temporary CA cannot issue further names."""
    destination = STATE / "tls"
    if destination.exists():
        run("openssl", "verify", "-CAfile", destination / "ca.crt", "-verify_hostname", NAME,
            "-purpose", "sslserver", destination / "server.crt", stdout=subprocess.DEVNULL)
        return
    with tempfile.TemporaryDirectory(dir=STATE) as temp:
        p = Path(temp)
        crt = p / "certs"
        crt.mkdir()
        opts = dict(cwd=p, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        run("openssl", "req", "-new", "-x509", "-newkey", "rsa:3072", "-nodes", "-sha256",
            "-keyout", "ca.key", "-out", crt / "ca.crt", "-days", "365",
            "-subj", "/CN=DeskStream VM Lab " + secrets.token_hex(5),
            "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", **opts)
        run("openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes",
            "-keyout", crt / "server.key", "-out", "server.csr", "-subj", "/CN=" + NAME, **opts)
        (p / "extensions").write_text(
            "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
            f"extendedKeyUsage=serverAuth\nsubjectAltName=DNS:{NAME}\n")
        run("openssl", "x509", "-req", "-in", "server.csr", "-CA", crt / "ca.crt", "-CAkey", "ca.key",
            "-set_serial", "0x" + secrets.token_hex(16), "-days", "365", "-sha256",
            "-extfile", "extensions", "-out", crt / "server.crt", **opts)
        crt.rename(destination)


def prepare(args):
    archive = args.archive.resolve() if args.archive else next(iter(sorted(
        (ROOT / "dist").glob("deskstream-server-*-linux-x86_64.tar.gz"), reverse=True)), None)
    if not archive:
        raise FileNotFoundError("Supply the Linux release bundle and its .sha256 sidecar using --archive")
    expected = Path(str(archive) + ".sha256").read_text("ascii").split()[0]
    if hashlib.sha256(archive.read_bytes()).hexdigest() != expected:
        raise ValueError("Linux release SHA-256 mismatch")
    with tarfile.open(archive, "r:gz") as bundle:
        entry = bundle.getmember(archive.name.removesuffix(".tar.gz") + "/bin/desk-signal")
        if not entry.isfile():
            raise ValueError("Missing regular desk-signal binary")
        temp = STATE / "desk-signal.new"
        with temp.open("wb") as output:
            shutil.copyfileobj(bundle.extractfile(entry), output)
        temp.chmod(0o700)
        temp.replace(STATE / "desk-signal")
    provision_tools(args.tool_prefix)
    certificates()
    database = STATE / "signal.sqlite3"
    account_exists = False
    if database.exists():
        with sqlite3.connect(database) as db:
            account_exists = db.execute("SELECT 1 FROM users WHERE name=?", (ACCOUNT,)).fetchone()
    password = STATE / "account.password"
    if not password.exists():
        if account_exists:
            raise ValueError("Private account password missing from existing instance")
        password.write_text(secrets.token_urlsafe(32) + "\n")
    if not account_exists:
        run(STATE / "desk-signal", "--db", database, "user", "add", ACCOUNT,
            input=password.read_bytes())
    if not (STATE / "turn.secret").exists():
        (STATE / "turn.secret").write_text(secrets.token_hex(32) + "\n")
    print(f"Prepared {STATE} (login {ACCOUNT}, password file {password}).")


def configs(address):
    # Portproxy handles HTTPS and TURN client TCP; relay-to-relay UDP stays inside Ubuntu.
    (STATE / "Caddyfile").write_text(
        "{\n admin off\n auto_https off\n servers {\n protocols h1 h2\n }\n}\n"
        f"https://{NAME}:{HTTPS} {{\n bind {address}\n"
        f' tls "{STATE}/tls/server.crt" "{STATE}/tls/server.key"\n reverse_proxy 127.0.0.1:{SIGNAL}\n}}\n')
    secret = (STATE / "turn.secret").read_text().strip()
    (STATE / "turn.conf").write_text("\n".join([
        f"listening-ip={address}", f"relay-ip={address}", f"listening-port={TURN}",
        "min-port=53430", "max-port=53465", "max-bps=375000", "bps-capacity=750000",
        "user-quota=1", "realm=" + NAME, "use-auth-secret", "static-auth-secret=" + secret,
        "no-udp", "no-tcp-relay", "no-tls", "no-dtls", "no-cli", "no-multicast-peers",
        f"allowed-peer-ip={address}", "denied-peer-ip=0.0.0.0-255.255.255.255",
        "relay-threads=1", f"pidfile={STATE}/turn.pid", f"userdb={STATE}/turn.db",
        "simple-log", "log-file=stdout", "no-stdout-log",
    ]) + "\n")


def serve(address):
    configs(address)
    for host, port in [("127.0.0.1", SIGNAL), (address, TURN), (address, HTTPS)]:
        with socket.socket() as check:
            check.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            check.bind((host, port))
    turn_url = f"turn:{NAME}:{TURN}?transport=tcp"
    specs = [
        ("signal", [STATE / "desk-signal", "--db", STATE / "signal.sqlite3", "serve", "--listen",
                    f"127.0.0.1:{SIGNAL}"], dict(os.environ, DESK_TURN_URLS=turn_url, DESK_STUN_URLS="",
                                                 DESK_TURN_SECRET_FILE=str(STATE / "turn.secret"))),
        ("coturn", [binary("turnserver"), "-c", STATE / "turn.conf"], tool_env()),
        ("caddy", [binary("caddy"), "run", "--config", STATE / "Caddyfile", "--adapter", "caddyfile"],
         dict(os.environ, XDG_DATA_HOME=str(STATE / "xdg-data"), XDG_CONFIG_HOME=str(STATE / "xdg-config"))),
    ]
    stopping = False
    def stop(signum, frame):
        nonlocal stopping
        stopping = True
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    children = []
    marker = STATE / "stop"
    marker.unlink(missing_ok=True)
    try:
        for name, argv, env in specs:
            with (STATE / (name + ".log")).open("w") as log:
                children.append((name, subprocess.Popen(argv, env=env, cwd=STATE, stdout=log,
                                                        stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)))
        while not stopping and not marker.exists():
            for name, child in children:
                if child.poll() is not None:
                    raise RuntimeError(f"{name} stopped: see {STATE}/{name}.log")
            time.sleep(0.25)
    finally:
        for _, child in children:
            child.terminate()
        for _, child in children:
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
        marker.unlink(missing_ok=True)


def health(address):
    # Verify the actual name, CA and HTTPS response while bypassing unrelated host HTTP proxies.
    reply = subprocess.check_output([
        "curl", "--silent", "--show-error", "--fail", "--noproxy", "*", "--max-time", "4",
        "--cacert", str(STATE / "tls/ca.crt"), "--resolve", f"{NAME}:{HTTPS}:{address}",
        f"https://{NAME}:{HTTPS}/healthz"])
    if json.loads(reply).get("status") != "ok":
        raise ValueError("Unexpected signaling health response")
    with socket.create_connection((address, TURN), timeout=3):
        pass
    print(json.dumps(dict(wsl=address, https_port=HTTPS, turn_tcp_port=TURN, name=NAME,
                          ca_sha256=hashlib.sha256(subprocess.check_output([
                              "openssl", "x509", "-outform", "DER", "-in", STATE / "tls/ca.crt"])).hexdigest(),
                          account=ACCOUNT, state=str(STATE))))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["prepare", "serve", "status", "stop"])
    p.add_argument("--archive", type=Path)
    p.add_argument("--tool-prefix", type=Path, help="Existing Ubuntu package extraction prefix")
    args = p.parse_args()
    os.umask(0o077)
    STATE.mkdir(parents=True, exist_ok=True, mode=0o700)
    if STATE.stat().st_mode & 0o077 or STATE.stat().st_uid != os.getuid():
        raise PermissionError(f"Expected a private directory owned by the current user: {STATE}")
    if args.action == "status":
        health(wsl_address())
        return
    with (STATE / "run.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if args.action != "stop":
                raise SystemExit("Lab is running or being prepared")
            (STATE / "stop").touch()
            for _ in range(60):
                time.sleep(0.25)
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    continue
            else:
                raise TimeoutError("The running lab did not shut down")
            return
        if args.action == "prepare":
            prepare(args)
        elif args.action == "serve":
            serve(wsl_address())


if __name__ == "__main__":
    main()
