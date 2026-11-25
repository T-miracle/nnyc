"""Bundle an optimized Linux x86_64 server with its prebuilt Compose deployment."""
import argparse
import gzip
import hashlib
import io
import os
from pathlib import Path
import struct
import tarfile
import tempfile
import tomllib


def add(archive, root, name, data, mode=0o644):
    """Write a deterministic file entry under the versioned distribution directory."""
    entry = tarfile.TarInfo(f"{root}/{name}")
    entry.mode = mode
    entry.size = len(data)
    archive.addfile(entry, io.BytesIO(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    deploy = Path(__file__).resolve().parent
    repo = deploy.parent
    version = tomllib.loads((repo / "Cargo.toml").read_text("utf-8"))["workspace"]["package"]["version"]
    name = f"deskstream-server-{version}-linux-x86_64"
    binary = args.binary.read_bytes()
    if len(binary)<64 or binary[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", binary, 18)[0] != 62:
        parser.error("binary must be a little-endian 64-bit Linux x86_64 ELF")
    target = args.output or repo / "dist"
    target.mkdir(parents=True, exist_ok=True)
    path = target / (name + ".tar.gz")
    fd, temporary = tempfile.mkstemp(dir=target, suffix=".partial")
    try:
        with os.fdopen(fd,"wb") as output, gzip.GzipFile(fileobj=output,filename="",mode="wb",mtime=0) as gzip_out:
            with tarfile.open(fileobj=gzip_out,mode="w|") as archive:
                add(archive,name,"bin/desk-signal",binary,0o755)
                # The release entry point sits one level above the source deployment guide.
                readme = (deploy/"README.md").read_bytes()
                add(archive,name,"README.md",readme.replace(b"](existing-nginx/", b"](deploy/existing-nginx/"))
                for notice in ["THIRD-PARTY-RUST.txt","THIRD-PARTY-RUST.zip"]:
                    add(archive,name,notice,(repo/"packaging"/notice).read_bytes())
                deployment_files = [
                    "Caddyfile", "compose.yaml", "configure.py", "verify_linux.py", "coturn/Dockerfile",
                    "existing-nginx/README.md", "existing-nginx/compose.yaml",
                    "existing-nginx/site.conf.example",
                ]
                for file in deployment_files:
                    add(archive,name,"deploy/"+file,(deploy/file).read_bytes())
                add(archive,name,"deploy/signal.Dockerfile",(deploy/"binary.Dockerfile").read_bytes())
                add(archive,name,"deploy/signal.Dockerfile.dockerignore",b"**\n!bin/\n!bin/desk-signal\n")
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    path.with_name(path.name+".sha256").write_text(f"{digest}  {path.name}\n",encoding="ascii")
    print(f"{path} {digest}")


if __name__ == "__main__":
    main()
