"""Generate auditable release target catalogs from Cargo's locked graph and published archives."""
import argparse
import hashlib
import io
import json
import re
import subprocess
import tarfile
import tomllib
import urllib.request
import zipfile
from collections import defaultdict
from pathlib import Path, PurePosixPath

PACKAGING = Path(__file__).resolve().parent
REPO = PACKAGING.parent
TARGETS = {
    "Windows": ("x86_64-pc-windows-msvc", ["desk-client", "desk-media", "desk-windows"]),
    "Linux": ("x86_64-unknown-linux-gnu", ["desk-signal"]),
}
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
LICENSE_NAME = re.compile(
    r"^(licen[cs]es?|copying|copyright|notices?|unlicen[cs]e|ofl|patents|authors)([._ -].*)?$"
    r"|[._-](licen[cs]e|notice)([._-](txt|md|rst))?$", re.I)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def cargo(*args, offline=False):
    """Cargo stdout is UTF-8, including when a checkout has non-ASCII paths."""
    cmd = ["cargo", *args, "--locked"]
    if offline:
        cmd.append("--offline")
    return subprocess.check_output(cmd, cwd=REPO).decode("utf-8")


def release_graph(offline):
    """Use target-filtered metadata and the selected binary roots' normal/build feature graph."""
    chosen = {}
    platforms = defaultdict(list)
    for label, (triple, roots) in TARGETS.items():
        metadata = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", triple, offline=offline))
        resolved = {item["id"] for item in metadata["resolve"]["nodes"]}
        packages = defaultdict(list)
        for package in metadata["packages"]:
            if package["id"] in resolved:
                packages[(package["name"], package["version"])].append(package)
        root_args = [arg for root in roots for arg in ("-p", root)]
        tree = cargo("tree", "--target", triple, "--edges", "normal,build", "--prefix", "none",
                     "--format", "{p}", *root_args, offline=offline)
        keys = set()
        for row in tree.splitlines():
            if not row.strip():
                continue
            match = re.fullmatch(r"([\w-]+) v(\S+)(?: .*|)", row.strip())
            if not match:
                raise ValueError(f"Unrecognized Cargo tree row: {row}")
            keys.add(match.groups())
        for name, version in sorted(keys):
            matches = packages[name, version]
            if len(matches) != 1:
                raise ValueError(f"Ambiguous Cargo package identity: {name} {version}")
            key = f"{name}:{version}"
            chosen[key] = matches[0]
            platforms[key].append(label)
    return chosen, platforms


def notice_path(name, declared):
    """Select standalone legal texts, including nested data/font/vendor notices."""
    path = PurePosixPath(name)
    if name == declared:
        return True
    # Icons/source files can contain words such as copyright in their filename.
    if path.suffix.lower() in (".svg", ".rs", ".c", ".cc", ".h", ".js", ".py", ".png", ".toml"):
        return False
    return bool(LICENSE_NAME.search(path.name) or
                any(part.lower() in ("licenses", "licences") for part in path.parts[:-1]))


def archive_notices(pkg, checksum):
    """Read only named notices from the registry tarball whose bytes match Cargo.lock."""
    folder = Path(pkg["manifest_path"]).parent
    crate = folder.parents[2] / "cache" / folder.parent.name / f'{pkg["name"]}-{pkg["version"]}.crate'
    with crate.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != checksum:
            raise ValueError(f"Cargo.lock checksum mismatch for {crate.name}")
    declared = pkg["license_file"]
    if declared and Path(declared).is_absolute():
        declared = Path(declared).relative_to(folder).as_posix()
    prefix = crate.name.removesuffix(".crate") + "/"
    with tarfile.open(crate, "r:gz") as archive:
        for item in archive:
            if not item.isfile() or not item.name.startswith(prefix):
                continue
            name = item.name[len(prefix):]
            if not notice_path(name, declared):
                continue
            data = archive.extractfile(item).read()
            if data.strip() and (b"\0" not in data or data.startswith((b"\xff\xfe", b"\xfe\xff"))):
                yield name, data
        # These are short upstream notices embedded in a documentation/source file.
        if pkg["name"] == "mac":
            readme = archive.extractfile(prefix + "README.md").read().replace(b"\r\n", b"\n")
            yield "README.md#Author-and-License", readme[readme.index(b"## Author"):]
        if pkg["name"] == "libsqlite3-sys":
            header = archive.extractfile(prefix + "sqlite3/sqlite3.h").read(16384)
            end = header.index(b"*/") + 2
            block = header[:end]
            if b"public domain" not in block and b"disclaims copyright" not in block:
                raise ValueError("Review the updated SQLite public-domain header")
            yield "sqlite3/sqlite3.h#public-domain-notice", block + b"\n"


def supplement(item, blobs, previous, offline, cache):
    """Recover pinned upstream text from a prior bundle/cache, or verify its HTTPS download."""
    digest = item["sha256"]
    member = f"texts/{digest}.txt"
    if digest in blobs:
        data = blobs[digest]
    elif previous and member in previous.namelist():
        data = previous.read(member)
    elif cache and (cache / digest).is_file():
        data = (cache / digest).read_bytes()
    elif not offline:
        with urllib.request.urlopen(item["source"], timeout=30) as response:
            data = response.read()
    else:
        raise ValueError(f"Missing offline supplement {digest}")
    if sha(data) != digest:
        raise ValueError(f"Changed supplemental license text: {item['source']}")
    blobs[digest] = data
    return {"source": item["source"], "role": item["role"], "sha256": digest}


def build(output, offline, cache):
    chosen, platforms = release_graph(offline)
    # Git's core.autocrlf can change a Windows checkout without changing the lockfile.
    lock_bytes = (REPO / "Cargo.lock").read_bytes().replace(b"\r\n", b"\n")
    lock = tomllib.loads(lock_bytes.decode("utf-8"))["package"]
    checksums = {(p["name"], p["version"], p["source"]): p["checksum"] for p in lock if "checksum" in p}
    pinlist = json.loads((PACKAGING / "rust-license-sources.json").read_text("utf-8"))
    blobs, entries = {}, {}
    for key, pkg in sorted(chosen.items()):
        entry = {"name": pkg["name"], "version": pkg["version"], "targets": sorted(platforms[key]),
                 "license": pkg["license"], "notices": []}
        entries[key] = entry
        if pkg["source"] is None:
            folder = Path(pkg["manifest_path"]).parent
            entry["workspace_source"] = folder.relative_to(REPO).as_posix()
            if entry["workspace_source"].startswith("vendor/"):
                for label in ("LICENSE", "NOTICE.md"):
                    data = (folder / label).read_bytes().replace(b"\r\n", b"\n")
                    digest = sha(data)
                    blobs[digest] = data
                    entry["notices"].append({"source": entry["workspace_source"] + "/" + label,
                                             "role": "vendored upstream", "sha256": digest})
            continue
        if pkg["source"] != CRATES_IO:
            raise ValueError(f"Add a reviewed source reader for {key} from {pkg['source']}")
        name, version = pkg["name"], pkg["version"]
        checksum = checksums[name, version, pkg["source"]]
        entry.update(archive=f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
                     archive_sha256=checksum, upstream=pkg["repository"] or pkg["homepage"])
        for path, data in archive_notices(pkg, checksum):
            digest = sha(data)
            blobs[digest] = data
            entry["notices"].append({"source": path, "role": "published crate", "sha256": digest})
    zip_path = output / "THIRD-PARTY-RUST.zip"
    previous = zipfile.ZipFile(zip_path) if zip_path.is_file() else None
    try:
        for item in pinlist:
            keys = [key for key in item["packages"] if key in entries]
            if keys:
                note = supplement(item, blobs, previous, offline, cache)
                for key in keys:
                    entries[key]["notices"].append(note)
    finally:
        if previous:
            previous.close()

    rows = sorted(entries.values(), key=lambda p: (p["name"], p["version"]))
    for row in rows:
        if "archive" in row and not row["notices"]:
            raise ValueError(f"Review missing upstream license text for {row['name']} {row['version']}")
        row["notices"].sort(key=lambda n: (n["source"], n["sha256"]))
    index = {"cargo_lock_sha256": sha(lock_bytes), "products": TARGETS, "packages": rows}
    text = [
        "DeskStream — Rust dependency licenses and source provenance",
        f"Cargo.lock SHA-256  {index['cargo_lock_sha256']}",
        "",
        "Windows x64 installer: desk-client.exe, desk-media.exe, desk-service.exe (desk-windows crate).",
        "Linux x86_64 GNU package: desk-signal.",
        "The catalog records default release features, normal dependencies, procedural macros and build dependencies.",
        "Development-only dependencies are excluded. Inclusion records a build input; some inputs run only during compilation.",
        "License expressions are reproduced from published crate metadata. Alternative grants retain their original wording.",
        "THIRD-PARTY-RUST.zip contains INDEX.json and the referenced exact-byte texts under texts/<SHA-256>.txt.",
        "The two products share this catalog. Each component has its target membership below.",
        "The workspace sources are the crates/ paths listed below. Their package manifests specify no project-wide license grant.",
        "Native codec libraries, Microsoft redistributables and deployment service images have separate upstream distributions.",
        "",
        "Behavioral references",
        "RustDesk: Windows session and privacy behavior; upstream GNU Affero General Public License version 3.",
        "https://github.com/rustdesk/rustdesk/blob/66070320b5c88836a6fa80f5c916276f583aed27/LICENCE",
        "Moonlight Qt: low-latency viewing and input behavior; upstream GNU General Public License version 3.",
        "https://github.com/moonlight-stream/moonlight-qt/blob/0444ec192ab7d5abcd11f808bc8f35433da7d79e/LICENSE",
        "DeskStream implements its own desktop, session and signalling code. These references are separate from the Cargo dependency graph.",
        "",
    ]
    for row in rows:
        text += [f"{row['name']} {row['version']}   [{' + '.join(row['targets'])}]",
                 f"  Declared license: {row['license'] or 'unspecified in workspace manifest'}"]
        if "workspace_source" in row:
            text.append("  Workspace source: " + row["workspace_source"])
        else:
            text += ["  Published source: " + row["archive"], "  SHA-256: " + row["archive_sha256"]]
            if row["upstream"]:
                text.append("  Project: " + row["upstream"])
            if not row["notices"]:
                text.append("  Standalone notice unavailable in the published archive.")
        for note in row["notices"]:
            text.append(f"  {note['role']}: {note['source']} -> texts/{note['sha256']}.txt")
        text.append("")
    catalog = ("\n".join(text) + "\n").encode("utf-8")
    payload = {"INDEX.json": (json.dumps(index, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
               "THIRD-PARTY-RUST.txt": catalog}
    payload.update({f"texts/{digest}.txt": data for digest, data in blobs.items()})
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as bundle:
        for name, value in sorted(payload.items()):
            info = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            info.create_system, info.external_attr = 3, 0o100644 << 16
            bundle.writestr(info, value, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    return {"THIRD-PARTY-RUST.txt": catalog, "THIRD-PARTY-RUST.zip": buf.getvalue()}, index, len(blobs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=PACKAGING)
    parser.add_argument("--offline", action="store_true", help="Use local crates and the existing notice bundle or supplement cache")
    parser.add_argument("--cache", type=Path, help="Optional directory containing supplemental texts named by SHA-256")
    parser.add_argument("--check", action="store_true", help="Rebuild in memory and compare with both existing output files")
    args = parser.parse_args()
    artifacts, index, count = build(args.output, args.offline, args.cache)
    args.output.mkdir(parents=True, exist_ok=True)
    for name, data in artifacts.items():
        path = args.output / name
        if args.check:
            if not path.is_file() or path.read_bytes() != data:
                raise SystemExit(f"Stale catalog artifact: {name}")
        else:
            path.write_bytes(data)
        print(sha(data), name)
    for label in TARGETS:
        print(label, sum(label in p["targets"] for p in index["packages"]), "packages including workspace")
    print(len(index["packages"]), "unique packages;", count, "unique text blobs")


if __name__ == "__main__":
    main()
