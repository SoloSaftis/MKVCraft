"""Local, ad-hoc signed Apple Silicon developer builds. No publication or uploads."""
import argparse
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-apple-darwin"
MINIMUM = "14.0"


def metadata(personal, version):
    name = "MKVCraft Personal" if personal else "MKVCraft"
    suffix = "personal" if personal else "public"
    return dict(
        CFBundleName=name,
        CFBundleDisplayName=name,
        CFBundleExecutable="MKVCraft",
        CFBundleIconFile="MKVCraft.icns",
        CFBundleIdentifier=f"com.github.solosaftis.mkvcraft.preview.{suffix}",
        CFBundlePackageType="APPL",
        CFBundleShortVersionString=version,
        CFBundleVersion=version,
        LSMinimumSystemVersion=MINIMUM,
        NSHighResolutionCapable=True,
        NSRemovableVolumesUsageDescription="Open selected discs and files on removable volumes.",
    )


def run(*args):
    subprocess.run(args, cwd=ROOT, check=True)


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def check_inputs(personal):
    expected = "true" if personal else "false"
    flag = f"pub const PERSONAL: bool = {expected};"
    if flag not in (ROOT / "src/firmware.rs").read_text(encoding="utf-8"):
        raise SystemExit("Edition mismatch. Use the corresponding source tree.")
    if os.environ.get("MKVCRAFT_BUNDLE_FIRMWARE"):
        raise SystemExit("Remove the Windows offline bundle setting before building.")
    graph = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                              "--filter-platform", TARGET))
    notices = (ROOT / "THIRD-PARTY.txt").read_text(encoding="utf-8")
    missing = [p["name"] for p in graph["packages"] if p["source"]
               and f'{p["name"]} {p["version"]}  ' not in notices]
    if missing:
        raise SystemExit(f"Missing dependency notices for {missing}")
    version, = [p["version"] for p in graph["packages"]
                if Path(p["manifest_path"]).resolve() == ROOT / "Cargo.toml"]
    return metadata(personal, version)


def make_icon(work, resources):
    icons = work / "MKVCraft.iconset"
    icons.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            suffix = "@2x" if scale == 2 else ""
            path = icons / f"icon_{size}x{size}{suffix}.png"
            pixels = str(size * scale)
            run("/usr/bin/sips", "-z", pixels, pixels, ROOT / "packaging/mkvcraft.png",
                "--out", path)
    run("/usr/bin/iconutil", "-c", "icns", icons, "-o", resources / "MKVCraft.icns")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--personal", action="store_true", help="Private source tree only")
    parser.add_argument("--check-inputs", action="store_true", help="Check metadata without building")
    args = parser.parse_args()
    info = check_inputs(args.personal)
    data = plistlib.dumps(info)
    if args.check_inputs:
        print(plistlib.loads(data)["CFBundleIdentifier"], TARGET, "inputs verified")
        return
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise SystemExit("Run the build on a native Apple Silicon Mac.")
    os.environ["MACOSX_DEPLOYMENT_TARGET"] = MINIMUM
    target = ROOT / "target-macos"
    os.environ["CARGO_TARGET_DIR"] = str(target)
    name = info["CFBundleName"]
    dest = target / (name + ".app")
    if os.path.lexists(dest):
        raise SystemExit(f"Move the previous build before proceeding. Found {dest}")
    flags = ["--locked", "--release", "--target", TARGET]
    run("cargo", "test", "--workspace", *flags)
    run("cargo", "build", *flags, "--bin", "MKVCraft")
    binary = target / TARGET / "release/MKVCraft"
    if output("/usr/bin/lipo", "-archs", binary) != "arm64":
        raise SystemExit("Expected an arm64 executable.")
    with tempfile.TemporaryDirectory(dir=target) as folder:
        work = Path(folder)
        app = work / dest.name
        contents = app / "Contents"
        resources = contents / "Resources"
        resources.mkdir(parents=True)
        exe = contents / "MacOS/MKVCraft"
        exe.parent.mkdir()
        shutil.copy2(binary, exe)
        (contents / "Info.plist").write_bytes(data)
        for path in ("THIRD-PARTY.txt", "firmware/LICENSE.txt"):
            shutil.copyfile(ROOT / path, resources / Path(path).name)
        make_icon(work, resources)
        run("/usr/bin/codesign", "--sign", "-", "--timestamp=none", app)
        run("/usr/bin/codesign", "--verify", "--strict", "--verbose=2", app)
        run(exe, "--firmware-self-test")
        app.rename(dest)
    print(f"Developer preview only. No notarization or distribution. Built {dest}")


if __name__ == "__main__":
    main()
