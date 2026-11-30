"""Package the normal Windows applications and the opt-in two-machine trace launchers."""

import argparse
import os
from pathlib import Path
import tempfile
from zipfile import ZipFile, ZIP_DEFLATED


def main():
    scripts = Path(__file__).resolve().parent
    root = scripts.parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary-dir", type=Path, default=root / "target" / "release")
    parser.add_argument("--output", type=Path, default=root / "dist" / "DeskStream-Session-Trace.zip")
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    fd, temp = tempfile.mkstemp(dir=args.output.parent, suffix=".partial")
    try:
        with os.fdopen(fd, "wb") as handle, ZipFile(handle, "w", compression=ZIP_DEFLATED) as archive:
            for name in ("Host-Trace.cmd", "Viewer-Trace.cmd"):
                archive.writestr(name, (scripts / name).read_text(encoding="ascii").replace("\n", "\r\n"))
            for name in ("Start-SessionTrace.ps1", "README.md"):
                archive.write(scripts / name, name)
            for name in ("desk-client.exe", "desk-media.exe", "desk-service.exe"):
                archive.write(args.binary_dir / name, "bin/" + name)
            for name in ("THIRD-PARTY-RUST.txt", "THIRD-PARTY-RUST.zip", "THIRD-PARTY.txt"):
                archive.write(root / "packaging" / name, "licenses/" + name)
        os.replace(temp, args.output)
    finally:
        Path(temp).unlink(missing_ok=True)
    print(args.output)


if __name__ == "__main__":
    main()
