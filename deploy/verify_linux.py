"""Check a release archive, boot a local instance and restore its live backup into a fresh directory."""
import argparse
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import re
import secrets
import select
import shutil
import subprocess
import tarfile
import tempfile
from urllib.error import HTTPError
from urllib.request import Request, build_opener, ProxyHandler
from zipfile import ZipFile


@contextmanager
def serving(binary, database):
    """Use an ephemeral loopback listener, terminating only this fixture's process."""
    with subprocess.Popen([binary,"--db",database,"serve","--listen","127.0.0.1:0"],
                          stdout=subprocess.PIPE,text=True) as child:
        try:
            if not select.select([child.stdout], [], [], 10)[0]:
                raise RuntimeError("signal server startup timed out")
            match = re.fullmatch(r"desk-signal listening on (127\.0\.0\.1:\d+)\n",child.stdout.readline())
            if not match:
                raise RuntimeError("unexpected listening address")
            yield "http://" + match[1]
        finally:
            child.terminate()
            try:
                child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                child.kill()


def call(base,path,payload=None,token=None):
    headers = {"Content-Type":"application/json"}
    if token: headers["Authorization"] = "Bearer "+token
    req = Request(base+path,headers=headers,data=None if payload is None else json.dumps(payload).encode())
    with build_opener(ProxyHandler({})).open(req,timeout=5) as reply:
        return json.load(reply)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive",type=Path)
    args = parser.parse_args()
    expected = args.archive.with_name(args.archive.name+".sha256").read_text("ascii").split()[0]
    if hashlib.sha256(args.archive.read_bytes()).hexdigest()!=expected:
        raise ValueError("archive SHA-256 mismatch")
    with tempfile.TemporaryDirectory(prefix="deskstream-release-") as temp:
        work = Path(temp)
        with tarfile.open(args.archive,"r:gz") as archive:
            archive.extractall(work, filter="data")
        root = work / args.archive.name.removesuffix(".tar.gz")
        binary = root/"bin/desk-signal"
        if not (root/"THIRD-PARTY-RUST.txt").read_text("utf-8").strip():
            raise ValueError("missing Rust dependency catalog")
        with ZipFile(root/"THIRD-PARTY-RUST.zip") as notices:
            if not notices.namelist() or notices.testzip() is not None:
                raise ValueError("invalid Rust license archive")
        subprocess.run(["python3",root/"deploy/configure.py","stream.example.com","203.0.113.10"],check=True)
        assert "bps-capacity=750000" in (root/"deploy/config/turnserver.conf").read_text()
        assert "COPY --chmod=0755 bin/desk-signal" in (root/"deploy/signal.Dockerfile").read_text()
        primary, snapshot, restored = (work/name for name in ["original.sqlite3","backup.sqlite3","restored.sqlite3"])
        password = secrets.token_urlsafe(24)
        subprocess.run([binary,"--db",primary,"user","add","restore-test"],input=password+"\n",text=True,check=True)
        with serving(binary,primary) as base:
            token = call(base,"/api/login",{"username":"restore-test","password":password})["token"]
            host = call(base,"/api/devices",{"name":"Restored host","kind":"both"},token)
            subprocess.run([binary,"--db",primary,"backup",snapshot],check=True)
            subprocess.run([binary,"--db",primary,"user","reset","restore-test"],input=secrets.token_urlsafe(24)+"\n",text=True,check=True)
            try: call(base,"/api/devices",token=token)
            except HTTPError as error: assert error.code==401
            else: raise AssertionError("original token remained valid after reset")
        shutil.copyfile(snapshot,restored)
        with serving(binary,restored) as base:
            cards = call(base,"/api/devices",token=token)["devices"]
            assert len(cards)==1 and cards[0]["id"]==host["id"] and cards[0]["online"] is False
            assert call(base,"/api/ws-ticket",{"device_id":host["id"],"device_secret":host["secret"]},token)["ticket"]
        print("Verified Linux archive, native HTTP service, live SQLite backup, reset rejection and restored enrollment.")


if __name__=="__main__": main()
