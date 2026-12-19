"""Check trusted local MKVCraft packages and optionally install for this user."""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

PROJECT = Path(__file__).resolve().parents[1]
LOCAL = PROJECT.parent / "MKVCraft-internal" / "Local"
EDITIONS = {
    "public": (PROJECT / "installers/Linux", "mkvcraft", "0.4.18"),
    "personal": (LOCAL / "My Versions/Linux", "mkvcraft-personal", "0.4.18"),
}
MIB = 1024 * 1024
# The publisher's unmodified MakeMKV 2.0.0 Linux archive. Optional in a package.
HELPER = "makemkv-bin-2.0.0.tar.gz"
HELPER_SHA = "f1265e74875a186efdfbbbec7459a64e969033515e53cbc4d805f0a374f0a124"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(MIB), b""):
            result.update(chunk)
    return result.hexdigest()


def check_library():
    root = LOCAL / "Firmware"
    index = root / "Library.json"
    require(index.resolve() == index and index.is_file()
            and index.stat().st_size <= 4 * MIB, "Missing or invalid Firmware/Library.json")
    db = json.loads(index.read_text(encoding="utf-8"))
    require(db["schema"] == 1 and len(db["records"]) == 849, "Unexpected library version")
    seen = set()
    for item in db["records"]:
        relative = Path(item["path"])
        path = root / relative
        require(not relative.is_absolute() and len(relative.parts) == 3
                and ".." not in relative.parts and path.resolve() == path
                and path not in seen and path.is_file(), "Missing or unsafe library path")
        seen.add(path)
        require(0 < path.stat().st_size == item["bytes"] <= 16 * MIB
                and digest(path) == item["sha256"], f"Library mismatch in {path.name}")
    print(f"Checked {len(seen)} files against the local index.")


def unpack(edition, stage, prefix, legacy=False, previous=False, v041=False, v042=False, v043=False, v044=False, v045=False, v046=False, v047=False, v048=False, v0417=False):
    folder, name, version = EDITIONS[edition]
    if v0417:
        version = "0.4.17"
    if v048:
        version = "0.4.8"
    if v047:
        version = "0.4.7"
    if v046:
        version = "0.4.6"
    if v045:
        version = "0.4.5"
    if v044:
        version = "0.4.4"
    if v043:
        version = "0.4.3"
    if v042:
        version = "0.4.2"
    if v041:
        version = "0.4.1"
    if previous:
        version = "0.4.0"
    if legacy:
        version = "0.3.0" if edition == "public" else "0.3.1"
    filename = f"{name}_{version}-1_amd64.deb"
    if not (folder / filename).exists() and (folder / version / filename).is_file():
        folder = folder / version
    package = folder / filename
    manifest = folder / "SHA256SUMS"
    require(package.is_file() and manifest.is_file(), f"Need {package} and {manifest}")
    require(package.resolve() == package and manifest.resolve() == manifest
            and package.stat().st_size <= 256 * MIB and manifest.stat().st_size <= MIB,
            f"Unexpected package path or size for {edition}")
    expected = re.findall(r"^([a-fA-F0-9]{64})  " + re.escape(filename) + "$",
                          manifest.read_text(encoding="utf-8"), re.MULTILINE)
    copy = stage / filename
    shutil.copyfile(package, copy)
    require(len(expected) == 1 and digest(copy) == expected[0].lower(),
            f"Missing, duplicate or incorrect checksum for {filename}")
    binary = f"bin/{name}"
    icon = f"share/icons/hicolor/256x256/apps/{name}.png"
    desktop = f"share/applications/{name}.desktop"
    wanted = {binary, icon, desktop, f"share/icons/hicolor/scalable/apps/{name}.svg",
              f"share/doc/{name}/README.md",
              f"share/licenses/{name}/THIRD-PARTY.txt", f"share/licenses/{name}/catalog.txt"}
    helper = f"share/{name}/{HELPER}"
    found = set()
    with tempfile.TemporaryFile(dir=stage) as payload:
        subprocess.run(["ar", "p", copy, "data.tar.gz"], stdout=payload, timeout=60, check=True)
        payload.seek(0)
        with tarfile.open(fileobj=payload, mode="r|gz") as archive:
            for member in archive:
                if member.isdir():
                    continue
                rel = member.name.removeprefix("usr/")
                limit = 256 if rel == binary else 32 if rel == helper else 8
                require(member.name == "usr/" + rel and rel in wanted | {helper} and rel not in found
                        and member.isfile() and 0 < member.size <= limit * MIB,
                        f"Unexpected payload in {filename}")
                found.add(rel)
                target = stage / rel
                target.parent.mkdir(exist_ok=True, parents=True)
                with archive.extractfile(member) as source, target.open("xb") as output:
                    shutil.copyfileobj(source, output)
                target.chmod(0o700 if rel == binary else 0o600)
    require(found - {helper} == wanted, f"Incomplete payload in {filename}")
    require(helper not in found or digest(stage / helper) == HELPER_SHA,
            f"Unexpected MakeMKV archive in {filename}")
    launcher = stage / desktop
    lines = launcher.read_text(encoding="utf-8").splitlines()
    for field, rel in (("Exec", binary), ("TryExec", binary), ("Icon", icon)):
        original = f"{field}={name}"
        require(lines.count(original) == 1, f"Unexpected desktop entry for {name}")
        path = prefix / rel
        lines[lines.index(original)] = f'{field}="{path}"' if field == "Exec" else f"{field}={path}"
    launcher.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return sorted(found)


def smoke_test(edition, stage):
    exe = stage / "bin" / EDITIONS[edition][1]
    print(f"{edition} checksum verified", flush=True)
    subprocess.run([exe, "--firmware-self-test"], check=True, timeout=90)
    if edition == "personal":
        result = subprocess.check_output([exe, "--firmware-search"], timeout=30)
        report = json.loads(result)
        require(report["indexed_files"] == 849 and report["reviewed_count"] == 58,
                "Unexpected personal inventory")


def install(stage, prefix, files):
    pending = []
    for rel in files:
        dest = prefix / rel
        require(dest.resolve() == dest and not dest.is_symlink(), f"Unsafe destination {dest}")
        if dest.exists():
            source = stage / rel
            require(dest.is_file() and dest.stat().st_size == source.stat().st_size
                    and digest(dest) == digest(source)
                    and (not rel.startswith("bin/") or os.access(dest, os.X_OK)),
                    f"Conflicting file at {dest}. Review and back it up before installing.")
        else:
            pending.append(dest)
    created = []
    try:
        for dest in pending:
            dest.parent.mkdir(exist_ok=True, parents=True)
            source = stage / dest.relative_to(prefix)
            os.link(source, dest)
            created.append((source, dest))
    except BaseException:
        for source, dest in reversed(created):
            if dest.exists() and not dest.is_symlink() and source.samefile(dest):
                dest.unlink()
        raise
    print(f"Installed {len(created)} new files under {prefix}. Existing files unchanged.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edition", choices=["both", *EDITIONS], default="both")
    versions = parser.add_mutually_exclusive_group()
    versions.add_argument("--v0417", action="store_true", help="use the 0.4.17 packages")
    versions.add_argument("--v048", action="store_true", help="use the 0.4.8 packages")
    versions.add_argument("--v047", action="store_true", help="use the 0.4.7 packages")
    versions.add_argument("--v046", action="store_true", help="use the 0.4.6 packages")
    versions.add_argument("--v045", action="store_true", help="use the 0.4.5 packages")
    versions.add_argument("--v044", action="store_true", help="use the 0.4.4 packages")
    versions.add_argument("--v043", action="store_true", help="use the 0.4.3 packages")
    versions.add_argument("--v042", action="store_true", help="use the 0.4.2 packages")
    versions.add_argument("--v041", action="store_true", help="use restored local 0.4.1 packages")
    versions.add_argument("--previous", action="store_true", help="use restored local 0.4.0 packages")
    versions.add_argument("--legacy", action="store_true", help="use the earlier 0.3.0 public / 0.3.1 Personal packages")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="check without installing (default)")
    mode.add_argument("--install", action="store_true", help="install under ~/.local")
    parser.add_argument("--verify-library", action="store_true", help="also hash the private archive")
    args = parser.parse_args()
    require(sys.platform == "linux" and platform.machine() == "x86_64", "Requires x86-64 Linux")
    require(os.geteuid() != 0, "Run as your desktop user without sudo")
    libc, version = platform.libc_ver()
    require(libc == "glibc" and tuple(map(int, version.split(".")[:2])) >= (2, 35),
            "Requires glibc 2.35 or newer")
    require(shutil.which("ar"), "Install binutils for ar")
    if os.environ.get("DISPLAY") and not os.environ.get("WAYLAND_DISPLAY"):
        try:
            ctypes.CDLL("libxkbcommon-x11.so.0")
        except OSError as error:
            raise ValueError("X11 needs libxkbcommon-x11-0 (Ubuntu) or libxkbcommon-x11 "
                             "(Fedora and Arch). Install it using the system package manager.") from error
    home = Path.home().resolve()
    require(not re.search(r'["$%\x60\\\x00-\x1f]', str(home)), "Unsupported home directory name")
    prefix = home / ".local"
    require(prefix.resolve() == prefix, "Use a real ~/.local directory")
    if args.verify_library:
        check_library()
    editions = list(EDITIONS) if args.edition == "both" else [args.edition]
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir=home) as folder:
        stage = Path(folder)
        files = []
        for edition in editions:
            files.extend(unpack(edition, stage, prefix, args.legacy, args.previous, args.v041, args.v042, args.v043, args.v044, args.v045, args.v046, args.v047, args.v048, args.v0417))
        for edition in editions:
            smoke_test(edition, stage)
            if not (args.legacy or args.previous):
                binary = stage / "bin" / EDITIONS[edition][1]
                # Measure the staged program itself. No hardware or user media is opened.
                result = json.loads(subprocess.check_output(
                    [binary, "--benchmark-file", binary, "--full"], timeout=60))
                stats = result["stats"]
                require(result["full"] is True and stats["bytes"] == binary.stat().st_size
                        and stats["errors"] == 0 and stats["retries"] == 0,
                        f"Read benchmark failed for {edition}")
                print(f"{edition} read benchmark passed")
        if args.install:
            install(stage, prefix, files)
        else:
            print("Checks passed. No installation requested.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, tarfile.TarError) as error:
        sys.exit(f"Setup stopped: {error}")
