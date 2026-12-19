#!/usr/bin/env python3
"""Bundle one built executable with the publisher's unmodified MakeMKV download.

  bundle.py windows MKVCraft.exe Setup_MakeMKV_v2.1.0.exe OUTPUT.zip
  bundle.py linux EXECUTABLE NAME makemkv-bin-2.0.0.tar.gz OUTPUT.tar.gz

The MakeMKV licence allows redistribution in original unmodified form. Each
download is checked against a pinned SHA-256 and copied byte for byte.
"""
import gzip
import hashlib
import io
from pathlib import Path
import sys
import tarfile
import zipfile

PINS = {
    "Setup_MakeMKV_v2.1.0.exe": "909a02f46f5189d548573b13b12131e2343d02ceeba06f456b2dbf09abafe3dc",
    "makemkv-bin-2.0.0.tar.gz": "f1265e74875a186efdfbbbec7459a64e969033515e53cbc4d805f0a374f0a124",
}
NOTE = b"""MakeMKV is a separate program by GuinpinSoft inc. This package includes the
publisher's original, unmodified download so MKVCraft can read LibreDrive status.
Its own licence applies and is included inside that file. MKVCraft works without it.
"""


def vendor(path):
    data = Path(path).read_bytes()
    name = Path(path).name
    if hashlib.sha256(data).hexdigest() != PINS.get(name):
        raise SystemExit(f"{name} is not the pinned original download.")
    return name, data


def windows(exe, setup, output):
    files = [("MKVCraft.exe", Path(exe).read_bytes()), vendor(setup),
             ("MakeMKV-NOTICE.txt", NOTE.replace(b"\n", b"\r\n"))]
    if not files[0][1].startswith(b"MZ"):
        raise SystemExit("Expected a Windows executable.")
    with zipfile.ZipFile(output, "x", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for name, data in files:
            info = zipfile.ZipInfo(name, (2020, 1, 1, 0, 0, 0))
            info.compress_type, info.external_attr = zipfile.ZIP_DEFLATED, 0o644 << 16
            archive.writestr(info, data)


def linux(exe, name, helper, output):
    files = [(name, Path(exe).read_bytes(), 0o755), (*vendor(helper), 0o644),
             ("MakeMKV-NOTICE.txt", NOTE, 0o644)]
    if not files[0][1].startswith(b"\x7fELF"):
        raise SystemExit("Expected a Linux executable.")
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for member, data, mode in files:
            info = tarfile.TarInfo(member)
            info.size, info.mode, info.uname, info.gname = len(data), mode, "root", "root"
            archive.addfile(info, io.BytesIO(data))
    with open(output, "xb") as target:
        target.write(gzip.compress(raw.getvalue(), mtime=0))


if __name__ == "__main__":
    kinds = {"windows": (windows, 3), "linux": (linux, 4)}
    if len(sys.argv) < 2 or sys.argv[1] not in kinds or len(sys.argv) != kinds[sys.argv[1]][1] + 2:
        raise SystemExit(__doc__)
    kinds[sys.argv[1]][0](*sys.argv[2:])
