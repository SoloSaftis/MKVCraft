# Set up MKVCraft on a Linux PC

**For educational purposes only.** This guide covers the public and local Personal 0.4.8 builds. Personal adds an offline inventory and reviewed packages. Both editions enforce the same device checks. Linux includes the [native DriveCraft engine](DRIVECRAFT.md) and an optional [live LibreDrive check](#live-libredrive-verification). Production writes are locked. See the [experimental Linux exception for Pioneer 1.01 → 1.05](DRIVECRAFT.md).

## Paste this into Codex

Open the **parent directory** containing the two folders on the destination PC.

> Set up both MKVCraft editions for my Linux desktop account. Read MKVCraft/AGENTS.md, MKVCraft/docs/LINUX.md and MKVCraft-internal/AGENTS.md and HANDOVER.md. Use the transferred local packages. Verify their provenance and checksums, check the full library if present, then run the per-user setup. Verify both launchers, offline diagnostics, the Personal inventory and a test export using an authorized sample if available. Check desktop and drive permissions without modifying the drive. Report what passed and any missing dependencies. Preserve existing files. Do not inspect History, upload private data, change firmware, set credentials or publish anything.

## What to copy

Close the applications and finish builds before copying. Keep the two folders side by side with their original spelling. Use a trusted encrypted transfer and a private destination owned by your Linux account. Windows access restrictions may be lost. A Git clone or a tool that skips ignored files omits the installers and private data.

```text
your-folder/
├── MKVCraft/
│   ├── AGENTS.md
│   ├── docs/
│   ├── packaging/setup_linux.py
│   └── installers/Linux/
│       ├── mkvcraft_0.4.8-1_amd64.deb
│       └── SHA256SUMS
└── MKVCraft-internal/
    ├── AGENTS.md
    ├── HANDOVER.md
    └── Local/
        ├── My Versions/Linux/
        │   ├── mkvcraft-personal_0.4.8-1_amd64.deb
        │   └── SHA256SUMS
        ├── Development/              (for rebuilding Personal)
        └── Firmware/                 (for rebuilding or verifying the archive)
            └── Library.json
```

The helper also accepts a matching package and manifest together under a `0.4.8` subfolder of each Linux directory when the current package is absent at the top level. For a smaller transfer include the files shown above, keeping the two DEBs and both manifests. The installed Personal app can search its embedded index offline without the raw archive. For maintenance copy the source trees and all of `Development` and `Firmware`. Leave sensitive history, credentials, Windows tools and generated build caches behind when possible. Git metadata is optional for installation. Treat any copied Git configuration and hooks as executable content and review before use.

## Check and install

Use a regular Linux desktop account on x86-64 with glibc 2.35+, Python 3.9+ and `ar` from binutils. Allow 1 GB of free space beyond the copied files for staging. Use the distribution's package manager for missing dependencies. On Debian or Ubuntu install `python3 binutils libxkbcommon-x11-0`. On Fedora or Arch use `python3 binutils libxkbcommon-x11` or `python binutils libxkbcommon-x11` respectively. The X11 keyboard library is necessary for X11 sessions and the X11 fallback on Wayland. Check graphics, X11 or Wayland and a working desktop portal. No Rust toolchain, AI account or network is needed for a complete prebuilt transfer.

1. Compare package hashes against trusted originals. Use the [v0.4.8 manifest](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.8/SHA256SUMS.txt) for the public packages and the trusted handover checksums for Personal. A manifest copied with an unsigned package alone cannot establish who produced it. The check step runs the binaries.
2. From the parent folder run the following commands in order. Stop on any failure.

```sh
cd MKVCraft
uname -m
getconf GNU_LIBC_VERSION
python3 --version
command -v ar
python3 packaging/setup_linux.py --check
python3 packaging/setup_linux.py --install
```

For a full transfer add `--verify-library` to the check command. This hashes every indexed file against `Library.json`. A mismatch means stop and recover the affected files from a trusted backup. Do not regenerate checksums to silence the error.

The [setup script](../packaging/setup_linux.py) reads the fixed DEB payloads on compatible distributions, checks SHA-256 and runs offline diagnostics before installation. No package scripts run. Files go under `~/.local`, without sudo. An identical re-run leaves installed files alone. A conflicting file stops installation. Use one installation method per edition. For system packages follow the [distribution guide](../README.md#linux-installation) with the matching package name.

The current setup also runs a full read of each staged executable to check the benchmark engine. This never opens a drive. Use the current DEB for the per-user method even on Fedora and Arch. For native system installs use the RPM on Fedora or the Arch package on CachyOS. Use the matching 0.4.8 package from each edition and allow the package manager to resolve current distribution dependencies. Avoid mixing system and per-user installations.

For recovery from 0.4.8, close both apps and follow the removal instructions below. Restore the 0.4.7 packages and their original manifests from your backup. Use `--v047` with the check and install commands. The setup helper never silently picks an older package.

## Live LibreDrive verification

Version 0.4.3 and later support live status checks. Version 0.4.8 adds a separately installed compatibility helper tested on a physical drive. Version 0.4.2 only checks the catalogue. Both checks are read-only. Never use a model name or a catalogue match as proof that LibreDrive is enabled.

1. Install the native x86-64 [MakeMKV Linux release](https://forum.makemkv.com/forum/viewtopic.php?f=3&t=224) with its shared libraries, subject to the publisher's terms. Use the original **2.1.0 binary**. The publisher may specify a different version for the open-source libraries. A Flatpak alone, a wrapper script or a modified binary cannot provide the verified helper. The rest of MKVCraft works without it.
2. As your normal desktop user, run the helper check below. It verifies the executable and runs the diagnostic version command without opening a drive. Substitute `mkvcraft-personal` for the Personal edition. Use the full path under `~/.local/bin` if needed.
3. Connect the drive, close other optical applications and run the second command. It queries each detected optical drive. In the app, select the same drive, open **Firmware → My drive** and select **Refresh**. Compare status, platform and revision. Keep working firmware unchanged.

```sh
mkvcraft --check-libredrive
mkvcraft --drive-info
```

- **No drive** — check that the computer exposes the optical drive as `/dev/sr0` or another numbered `sr` device. A mounted folder or virtual machine without optical device access is insufficient.
- **No verified helper** — check the installation, version and shared libraries. The helper must be a regular root-owned executable in `/usr/bin` or `/usr/local/bin`. It must not be setuid, setgid or writable by group or others. Avoid running the desktop as root, changing device permissions globally or bypassing the hash check.
- **Status unknown** — check normal user access to the optical and corresponding SCSI generic devices. Open MakeMKV and check its drive data, then close it and refresh. An identification-only block, missing drive-specific data, a changed device or a conflicting revision cannot verify status. If the check fails, share only the error and software versions. Keep raw diagnostic output, identifiers and keys private.

### If the 2.1.0 Linux diagnostic crashes

The native 2.1.0 version check can pass while the drive query exits with SIGSEGV. Keep the system installation. Under the publisher’s terms, download the [original 2.0.0 Linux binary archive](https://download.makemkv.com/download/old/makemkv-bin-2.0.0.tar.gz) separately and compare it with the [publisher’s SHA-256 list](https://download.makemkv.com/download/makemkv-sha-2.0.0.txt). Run these commands from the download directory as your desktop user.

```sh
mkvcraft --install-libredrive-helper makemkv-bin-2.0.0.tar.gz
mkvcraft --check-libredrive
mkvcraft --drive-info
```

Use `mkvcraft-personal` for Personal. Both editions share the same per-user diagnostic. MKVCraft checks the archive and extracts only the pinned amd64 executable into `~/.local/share/MKVCraft/helpers/2.0.0/makemkvcon`. It checks ownership, permissions and SHA-256 before use. Move that file out of the directory to return to the system helper. Neither executable is bundled. The compatibility helper returned the full LibreDrive report on a Pioneer drive with an empty tray. This check cannot confirm UHD playback or qualify a firmware update.

The app uses the [read-only Linux information command](https://forum.makemkv.com/forum/viewtopic.php?f=19&p=92705) with a detected device and a 15-second timeout. No firmware operation is authorized by this report. For maintenance, verify the [publisher's checksums](https://download.makemkv.com/download/makemkv-sha-2.1.0.txt) before inspecting any new binary. The 2.1.0 archive SHA-256 is `4f8b9d23bca6721193faf65be88acfa02513a7a683cb4deaf87cf17170c51b79`. The extracted `bin/amd64/makemkvcon` SHA-256 is `bad11071a3600d7029276933c96c18b0731318ef6ce770fed7cf36c3c21df6dc`. Review future versions separately. Never trust a new hash just because an installed file reports it.

## Verify on this PC

```sh
"$HOME/.local/bin/mkvcraft" --firmware-self-test
"$HOME/.local/bin/mkvcraft-personal" --firmware-self-test
"$HOME/.local/bin/mkvcraft-personal" --firmware-search
```

- Expect 19 simulated checks per edition. Personal should report 849 records in 15 manufacturer groups and 58 reviewed packages. Open **Firmware → My drive** for the automatic model and revision check. Linux displays the matching catalogue reference when unique and keeps the installed firmware when live evidence is unavailable. Search the Personal inventory under **Library**. A file hash can identify a blocked archive item. Never change a working drive on the basis of a match.
- Open **MKVCraft** and **MKVCraft Personal** from the menu, one at a time. If the menu needs refreshing, launch the absolute paths above without arguments. The installer does not edit your shell profile. On a custom XDG desktop, check that `~/.local/share/applications` is searched. Use `desktop-file-validate` from desktop-file-utils for launcher errors.
- Open **Benchmark** and test a large local file. Confirm that the separate window responds and a completed result appears after reopening. See [Drive benchmark](../README.md#drive-benchmark) for disc tests.
- Confirm the file chooser opens. Export a short authorized video to an empty folder and verify playback and selected tracks. For a missing drive check `lsblk`, the enclosure and permissions on `/dev/sr*`. Try a mounted folder. Do not use root or grant everyone write access to a device.
- Both editions can share `~/.config/MKVCraft/settings.conf` (or the XDG configuration directory). Choose valid Linux output and database paths. Restore only authorized data separately. Set up [optional chat and MCP](DOWNLOADS.md#optional-components) locally. Use separate client names with absolute executable paths and `--mcp`. Begin without optional grants. Personal adds the read-only `firmware_database` tool. Model queries need no file grant.

### Wayland windows

Launch from the desktop menu in your normal session. The main window, Benchmark, AI chat and DriveCraft use the same app ID within each edition. Each requests desktop decorations. When the compositor delegates the frame, the app draws a Wayland title bar and checks the desktop portal for the preferred button layout. Install a portal backend for your desktop and keep `dbus-send` available. GNOME can show only Close according to its preferences. KDE can draw the frame with its configured theme. The application never changes your desktop preferences.

For a Wayland-only check, launch `env -u DISPLAY "$HOME/.local/bin/mkvcraft"` in a Wayland session. Test minimize, restore from the overview or taskbar, maximize, restore and close. Check the separate Benchmark window and confirm closing it leaves the main window open. Repeat with `mkvcraft-personal`. Check drag, edge resize, screen scaling and file selection on each monitor. If the desktop exposes fewer actions, use its window menu or shortcuts. Check `echo "$XDG_SESSION_TYPE"` and the local graphics driver before troubleshooting a missing window.

## If you have only GitHub

For a system installation use the [DEB, RPM or Arch package](../README.md#linux-installation). For per-user public setup, place the [public DEB](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.8/mkvcraft_0.4.8-1_amd64.deb) and the [v0.4.8 manifest](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.8/SHA256SUMS.txt) in `installers/Linux`. Save the manifest there as `SHA256SUMS`. Add `--edition public` to both setup commands for 0.4.8. Leave out `--verify-library` for a public-only installation. Use `--legacy` only when restoring v0.3.0 with its original manifest. Alternatively [build from source](MAINTENANCE.md).

If you moved an existing database from Windows, follow [Disc keys and KEYDB.cfg setup](keys/README.md) to select its Linux path.

Neither repository supplies the personal executable, private source, firmware, keys or accounts. To reproduce Personal you must supply your own authorized materials and implementation or restore the private backup. See [edition requirements and rebuild instructions](MAINTENANCE.md#personal-edition). Never label a public binary as Personal to pass a missing-file check.

## Recovery

For a checksum failure, missing file, unexpected architecture, unsupported glibc or failed self-test, keep the prior working version. Verify the source and copy again. A non-executable home, symlinked installation directories or separate filesystems that prevent hard links may require the native package manager. Do not weaken permissions on the whole home directory.

For a per-user upgrade or removal, close both apps and MCP clients. Back up the settings and the exact files below for the chosen name (`mkvcraft` or `mkvcraft-personal`). Move only files you verified belong to that installation to a private backup outside the launcher search path. Leave unrelated files in place. Install the new set or restore the previous set and test again. Use the original package manager for a system install.

```text
~/.local/bin/NAME
~/.local/share/applications/NAME.desktop
~/.local/share/icons/hicolor/256x256/apps/NAME.png
~/.local/share/icons/hicolor/scalable/apps/NAME.svg
~/.local/share/doc/NAME/README.md
~/.local/share/licenses/NAME/THIRD-PARTY.txt
~/.local/share/licenses/NAME/catalog.txt
```
