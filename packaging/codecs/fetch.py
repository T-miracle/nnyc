"""Fetch and verify the inputs to build.sh into the supplied codec cache."""
import argparse
import concurrent.futures
import hashlib
import json
from pathlib import Path
import shutil
import urllib.request

FILES = {
    "ffmpeg.tar.xz": ("https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz", "7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3"),
    "nv.tar.gz": ("https://codeload.github.com/FFmpeg/nv-codec-headers/tar.gz/refs/tags/n13.1.15.0", "2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7"),
    "vpl.tar.gz": ("https://codeload.github.com/intel/libvpl/tar.gz/refs/tags/v2.17.0", "4de3e2faf1e8307fb282e4a43f443191810f6a6b0a484fffa7995ba1c814c6ec"),
    "openh264.tar.gz": ("https://codeload.github.com/cisco/openh264/tar.gz/refs/tags/v2.7.0", "5178775c8b440073e70920e97d195efff721c0e56d0a78cc82c919e95d54924d"),
    "toolchain.tar.xz": ("https://github.com/mstorsjo/llvm-mingw/releases/download/20261117/llvm-mingw-20261117-ucrt-ubuntu-22.04-x86_64.tar.xz", "e7a15a49a2ea95e9f3d8a9d0cfabe5052a4b10fb4777cc54de5a8c27b64bb701"),
    "nasm.deb": ("https://archive.ubuntu.com/ubuntu/pool/universe/n/nasm/nasm_2.16.01-1build1_amd64.deb", "22eede0f2dd62343b0298182f62f7485704fe02f166395b02c92a8883377e0b3"),
    "cmake.tar.gz": ("https://github.com/Kitware/CMake/releases/download/v3.31.8/cmake-3.31.8-linux-x86_64.tar.gz", "630615d8e98ac33eba7fbe472626dff5c899c85af3c024585ae109166a6909d0"),
}

def fetch(cache, name):
    url, expected = FILES[name]
    path = cache / name
    if path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == expected:
        return
    temp = path.with_suffix(path.suffix + ".partial")
    with urllib.request.urlopen(url, timeout=120) as source, temp.open("wb") as dest:
        shutil.copyfileobj(source, dest)
    if hashlib.sha256(temp.read_bytes()).hexdigest() != expected:
        raise ValueError(f"SHA-256 mismatch for {name}")
    temp.replace(path)

def headers(cache):
    # Download just the public headers from the immutable upstream Git tree.
    repo = "GPUOpen-LibrariesAndSDKs/AMF"
    ref = "57ee0cfb0e1a08d9041f77435653794c1b012be0"
    tree = json.load(urllib.request.urlopen(f"https://api.github.com/repos/{repo}/git/trees/{ref}?recursive=1"))
    def header(entry):
        name = entry["path"]
        path = cache / "amf-headers" / name
        data = path.read_bytes() if path.is_file() else None
        def valid(b):
            return b is not None and hashlib.sha1(b"blob " + str(len(b)).encode() + b"\0" + b).hexdigest() == entry["sha"]
        if not valid(data):
            data = urllib.request.urlopen(f"https://raw.githubusercontent.com/{repo}/{ref}/{name}", timeout=60).read()
            if not valid(data):
                raise ValueError(f"Header mismatch for {name}")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
    selected = [e for e in tree["tree"] if e["type"] == "blob" and
                (e["path"].startswith("amf/public/include/") or e["path"] == "LICENSE.txt")]
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        list(pool.map(header, selected))

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    args = parser.parse_args()
    args.cache.mkdir(parents=True, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        list(pool.map(lambda name: fetch(args.cache, name), FILES))
    headers(args.cache)
