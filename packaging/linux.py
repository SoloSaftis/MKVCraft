#!/usr/bin/env python3
"""Make unsigned x86-64 packages from one already-built Linux release.

Run with Python 3.11+ and libzstd. The payload contains no scripts or drivers.
"""
import ctypes as ct
import ctypes.util
import gzip
import hashlib
import io
import os
from pathlib import Path
import struct
import sys
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PACK = ROOT / "packaging"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf8"))["package"]["version"]
# Package revision for a rebuild of the same application version.
PKGREL = os.environ.get("MKVCRAFT_PKGREL", "1")
if not (PKGREL.isascii() and PKGREL.isdigit() and 0 < int(PKGREL) < 100):
    raise SystemExit("MKVCRAFT_PKGREL must be a number from 1 to 99.")
REL = VERSION + "-" + PKGREL
DESCRIPTION = "Back up Blu-ray discs and save selected titles as MKV files"
MAINTAINER = "MKVCraft project <builder@localhost>"
BIN = "usr/bin/mkvcraft"
# The publisher's unmodified MakeMKV 2.0.0 Linux archive. Its licence allows
# redistribution in original form. Keep the download out of Git.
HELPER = PACK / "vendor" / "makemkv-bin-2.0.0.tar.gz"
HELPER_SHA = "f1265e74875a186efdfbbbec7459a64e969033515e53cbc4d805f0a374f0a124"


def zstandard(data):
    """Use libzstd's one-shot API and verify the frame before returning."""
    lib = (os.environ.get("MKVCRAFT_ZSTD") or
           (ctypes.util.find_library("zstd") if os.name != "nt" else None))
    if not lib:
        raise SystemExit("Install libzstd or set MKVCRAFT_ZSTD to its absolute path.")
    z = ct.CDLL(lib)
    size, ptr = ct.c_size_t, ct.c_void_p
    for method, args in [(z.ZSTD_compressBound, [size]),
                         (z.ZSTD_compress, [ptr, size, ptr, size, ct.c_int]),
                         (z.ZSTD_decompress, [ptr, size, ptr, size])]:
        method.argtypes, method.restype = args, size
    buf = ct.create_string_buffer(z.ZSTD_compressBound(len(data)))
    n = z.ZSTD_compress(buf, len(buf), data, len(data), 12)
    if n > len(buf):
        raise ValueError("Zstandard compression failed")
    check = ct.create_string_buffer(len(data))
    if z.ZSTD_decompress(check, len(check), buf, n) != len(data) or check.raw != data:
        raise ValueError("Bad Zstandard frame")
    return buf.raw[:n]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def tar(files, stamp, directories=False):
    output = io.BytesIO()
    entries = {}
    if directories:
        for name in files:
            parents = name.split("/")[:-1]
            for i in range(len(parents)):
                entries["/".join(parents[:i+1]) + "/"] = (b"", 0o755)
    with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name, (data, mode) in {**entries, **files}.items():
            info = tarfile.TarInfo(name)
            info.mtime, info.mode, info.size = stamp, mode, len(data)
            info.uname = info.gname = "root"
            if name.endswith("/"):
                info.type = tarfile.DIRTYPE
            archive.addfile(info, io.BytesIO(data))
    return output.getvalue()


def deb(files, stamp):
    size = sum(len(data) for data, _ in files.values())
    control = f"""Package: mkvcraft
Version: {REL}
Section: video
Priority: optional
Architecture: amd64
Maintainer: {MAINTAINER}
Installed-Size: {(size+1023)//1024}
Depends: libc6 (>= 2.35), libgcc-s1, libvulkan1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libxcursor1, libxi6, libxrandr2, xdg-desktop-portal
Recommends: mesa-vulkan-drivers, xdg-utils
Description: {DESCRIPTION}
 Supports UDF images, local disc folders and optical drives.
"""
    md5sums = "".join(hashlib.md5(data, usedforsecurity=False).hexdigest() +
                      "  " + name + "\n" for name, (data, _) in files.items())
    meta = {"control": (control.encode(), 0o644), "md5sums": (md5sums.encode(), 0o644)}
    result = bytearray(b"!<arch>\n")
    for name, data in [("debian-binary", b"2.0\n"),
                       ("control.tar.gz", gzip.compress(tar(meta, stamp), mtime=0)),
                       ("data.tar.gz", gzip.compress(tar(files, stamp, True), mtime=0))]:
        result.extend(f"{name:<16}{stamp:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}\x60\n".encode())
        result.extend(data)
        if len(data) % 2:
            result.extend(b"\n")
    return bytes(result)


def arch(files, stamp):
    size = sum(len(data) for data, _ in files.values())
    meta = f"""pkgname = mkvcraft
pkgbase = mkvcraft
pkgver = {REL}
pkgdesc = {DESCRIPTION}
builddate = {stamp}
packager = {MAINTAINER}
size = {size}
arch = x86_64
license = LicenseRef-All-Rights-Reserved
depend = glibc>=2.35
depend = gcc-libs
depend = vulkan-icd-loader
depend = libxkbcommon
depend = libxkbcommon-x11
depend = wayland
depend = libx11
depend = libxcursor
depend = libxi
depend = libxrandr
depend = xdg-desktop-portal
optdepend = xdg-utils: Open external links
xdata = pkgtype=pkg
"""
    contents = {".PKGINFO": (meta.encode(), 0o644), **files}
    mtree = "#mtree\n/set type=file uid=0 gid=0\n"
    for name, (data, mode) in contents.items():
        mtree += (f"./{name} mode={mode:o} time={stamp}.0 size={len(data)} "
                  f"sha256digest={sha(data)}\n")
    contents[".MTREE"] = (gzip.compress(mtree.encode(), mtime=0), 0o644)
    return zstandard(tar(contents, stamp, True))


def cpio(files, stamp):
    # SVR4 newc archive. Each filename and file body ends on a 4-byte boundary.
    out = bytearray()
    for index, (name, (data, mode)) in enumerate(
            [("./" + n, v) for n, v in files.items()] + [("TRAILER!!!", (b"", 0))], 1):
        fields = (index, 0o100000 | mode if mode else 0, 0, 0, 1, stamp,
                  len(data), 0, 1, 0, 0, len(name)+1, 0)
        out.extend(("070701" + "".join(f"{v:08x}" for v in fields) + name + "\0").encode())
        out.extend(bytes(-len(out) % 4))
        out.extend(data)
        out.extend(bytes(-len(out) % 4))
    return bytes(out)


def rpm_header(region, tags):
    """RPM v4 immutable header. Tag 62 is the signature region and 63 the main one."""
    index, store = bytearray(), bytearray()
    for tag, (kind, value) in sorted(tags.items()):
        values = value if isinstance(value, list) else [value]
        count = len(values)
        if kind in (3, 4):
            store.extend(bytes(-len(store) % (2 if kind == 3 else 4)))
            encoded = struct.pack(">" + ("H" if kind == 3 else "I") * count, *values)
        elif kind == 7:
            encoded, count = value, len(value)
        else:
            encoded = b"".join(v.encode() + b"\0" for v in values)
        index.extend(struct.pack(">IIII", tag, kind, len(store), count))
        store.extend(encoded)
    head = struct.pack(">IIII", region, 7, len(store), 16)
    store.extend(struct.pack(">IIiI", region, 7, -len(index)-16, 16))
    return (b"\x8e\xad\xe8\x01" + bytes(4) +
            struct.pack(">II", len(tags)+1, len(store)) + head + index + store)


def rpm(files, stamp):
    # Keep header and CPIO file order identical, with one inode per file.
    n = len(files)
    paths = ["/"+p for p in files]
    dirs = sorted({path.rsplit("/", 1)[0]+"/" for path in paths})
    sizes = [len(data) for data, _ in files.values()]
    requires = ["glibc", "libgcc", "vulkan-loader", "libxkbcommon", "libxkbcommon-x11", "libwayland-client",
                "libX11", "libXcursor", "libXi", "libXrandr", "xdg-desktop-portal", "xdg-utils"]
    raw = cpio(files, stamp)
    payload = gzip.compress(raw, compresslevel=9, mtime=0)
    header = rpm_header(63, {
        100: (8, ["C"]), 1000: (6, "mkvcraft"), 1001: (6, VERSION), 1002: (6, PKGREL),
        1004: (9, DESCRIPTION), 1005: (9, DESCRIPTION + "."),
        1006: (4, stamp), 1007: (6, "localhost"), 1009: (4, sum(sizes)),
        1014: (6, "LicenseRef-All-Rights-Reserved"), 1015: (6, "MKVCraft"),
        1016: (9, "Applications/Multimedia"), 1021: (6, "linux"), 1022: (6, "x86_64"),
        1028: (4, sizes), 1030: (3, [0o100000 | m for _, m in files.values()]),
        1033: (3, [0]*n), 1034: (4, [stamp]*n),
        1035: (8, [sha(data) for data, _ in files.values()]),
        1036: (8, [""]*n), 1037: (4, [0]*n), 1039: (8, ["root"]*n), 1040: (8, ["root"]*n),
        1044: (6, f"mkvcraft-{REL}.src.rpm"), 1045: (4, [0xffffffff]*n),
        1047: (8, ["mkvcraft"]), 1048: (4, [12]+[0]*(len(requires)-1)),
        1049: (8, requires), 1050: (8, ["2.35"]+[""]*(len(requires)-1)),
        1095: (4, [1]*n), 1096: (4, list(range(1,n+1))), 1097: (8, [""]*n),
        1112: (4, [8]), 1113: (8, [REL]),
        1116: (4, [dirs.index(p.rsplit("/",1)[0]+"/") for p in paths]),
        1117: (8, [p.rsplit("/",1)[1] for p in paths]), 1118: (8, dirs),
        1124: (6, "cpio"), 1125: (6, "gzip"), 1126: (6, "9"),
        5011: (4, 8), 5092: (8, [sha(payload)]), 5093: (4, 8), 5097: (8, [sha(raw)])
    })
    # These are format checksums. No signing credentials are used.
    body = header + payload
    sig = rpm_header(62, {
        269: (6, hashlib.sha1(header, usedforsecurity=False).hexdigest()),
        # RPMSIGTAG_SHA256 is HEADER_SIGBASE + 17. The preceding tag is reserved.
        273: (6, sha(header)), 1000: (4, len(body)),
        1004: (7, hashlib.md5(body, usedforsecurity=False).digest()), 1007: (4, len(raw))
    })
    lead = struct.pack(">4sBBHH66sHH16x", b"\xed\xab\xee\xdb", 3, 0, 0, 1,
                       f"mkvcraft-{REL}".encode(), 1, 5)
    return lead + sig + bytes(-len(sig) % 8) + body


def package(exe):
    binary = exe.read_bytes()
    if (not binary.startswith(b"\x7fELF\x02\x01") or binary[18:20] != b"\x3e\x00"
            or b"/lib64/ld-linux-x86-64.so.2\0" not in binary):
        raise SystemExit("Expected a dynamically linked Linux x86-64 executable.")
    stamp = int(os.environ.get("SOURCE_DATE_EPOCH", exe.stat().st_mtime))
    if not HELPER.is_file() or sha(HELPER.read_bytes()) != HELPER_SHA:
        raise SystemExit(f"Place the original {HELPER.name} from "
                         "https://download.makemkv.com/download/old/ in packaging/vendor.")
    files = {
        BIN: (binary, 0o755),
        "usr/share/applications/mkvcraft.desktop": ((PACK/"mkvcraft.desktop").read_bytes(), 0o644),
        "usr/share/doc/mkvcraft/README.md": ((ROOT/"README.md").read_bytes(), 0o644),
        "usr/share/icons/hicolor/256x256/apps/mkvcraft.png": ((PACK/"mkvcraft.png").read_bytes(), 0o644),
        "usr/share/icons/hicolor/scalable/apps/mkvcraft.svg": ((PACK/"mkvcraft.svg").read_bytes(), 0o644),
        "usr/share/licenses/mkvcraft/THIRD-PARTY.txt": ((ROOT/"THIRD-PARTY.txt").read_bytes(), 0o644),
        "usr/share/licenses/mkvcraft/catalog.txt": ((ROOT/"firmware/LICENSE.txt").read_bytes(), 0o644),
        f"usr/share/mkvcraft/{HELPER.name}": (HELPER.read_bytes(), 0o644)
    }
    output = ROOT / "installers" / "Linux"
    output.mkdir(exist_ok=True, parents=True)
    hashes = []
    for name, build in [(f"mkvcraft_{REL}_amd64.deb", deb),
                        (f"mkvcraft-{REL}.x86_64.rpm", rpm),
                        (f"mkvcraft-{REL}-x86_64.pkg.tar.zst", arch)]:
        data = build(files, stamp)
        path = output / name
        temp = path.with_suffix(path.suffix + ".part")
        temp.write_bytes(data)
        temp.replace(path)
        hashes.append(f"{sha(data)}  {name}\n")
        print(name, len(data), "bytes")
    (output/"SHA256SUMS").write_bytes("".join(hashes).encode())


if __name__ == "__main__":
    package(Path(sys.argv[1]) if len(sys.argv) == 2 else ROOT/"target/release/MKVCraft")
