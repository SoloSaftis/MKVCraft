# MKVCraft

MKVCraft is a Windows and Linux desktop app for backing up Blu-ray discs and saving selected titles as MKV files without re-encoding. It reads compatible 4K discs, disc folders and images. It uses the title and cover stored on the disc when available.

![MKVCraft in dark mode showing a 1080p video and English and Norwegian audio tracks](docs/screenshots/titles.png)

## Getting started

To run the app from this checkout, follow the [development instructions](#development) and run `cargo run --locked`. If you already have a package, use the installation instructions below.

1. On Linux, follow the instructions below. On Windows, choose the current-user installer for a personal installation, the all-users installer for a shared PC, or extract the portable ZIP. Use one option at a time.
2. Open the disc. Check the drive information and scan results. For protected media, use **Disc keys** to choose your own authorized database. No keys are included. Unprotected media works without a database.
3. Select the titles, audio tracks and subtitles to save, choose a destination and select **Save titles**. Use **Back up** for a folder copy.
4. Check the saved files before storing the original. Try a sample and verify playback on the intended player.

The app saves settings in the current user's profile. On the first run it can reuse settings from Disc to MKV. The database path is stored locally. The update button checks a publication date and does not install a database or send disc identifiers. Opening the external website uses your browser.

## Output and preferences

In **Settings → Video**, choose the default output folder and the minimum title length. Lower the limit before opening a disc if you want to keep short extras.

![Light theme showing the destination options and the minimum title length](docs/screenshots/settings.png)

The screenshots use a synthetic video with two audio tracks. When two selected titles would have the same filename, MKVCraft adds a suffix. The desktop app asks before replacing existing files. The command-line save operation refuses to overwrite them.

## Linux installation

Use the package for your distribution on an x86-64 desktop with glibc 2.35 or newer. You need a working Vulkan driver, a desktop portal for file dialogs and access to the disc. The local packages are unsigned. Verify the checksum with the copy supplied by the distributor and use your system package manager. You can also run the matching command from the download directory.

| Distribution | Installation |
| --- | --- |
| Ubuntu | `sudo apt install ./mkvcraft_0.2.1-1_amd64.deb` |
| Fedora | `sudo dnf install ./mkvcraft-0.2.1-1.x86_64.rpm` |
| CachyOS | `sudo pacman -U ./mkvcraft-0.2.1-1-x86_64.pkg.tar.zst` |

Launch **MKVCraft** from the application menu in your regular account. The program looks for optical drives such as /dev/sr0. Select **Open disc** to read a mounted disc or use direct UDF access. If permission is denied, mount the disc in your file manager and choose **Open disc folder**. Unmount it before ejecting it. You can remove the package named **mkvcraft** with the same package manager.

Linux supports offline firmware checks and identifying local files. The verified flashing and LibreDrive reporting utilities require Windows. The Linux packages have been assembled and inspected on a Windows host. Installation, the Linux desktop and physical drive operation need testing on the target systems.

## Firmware

Start with **Firmware → Run offline safety tests**. The diagnostic uses synthetic drives. It does not perform an update or prove that a particular device can be flashed. Drive information depends on an optional supported installation of the diagnostic utility. Missing or unrecognized evidence blocks updates.

Only use the firmware feature when necessary. Changing firmware can disable features or permanently damage a drive. Hardware writes are experimental. The program requires a matching OEM image, a verified helper, stable AC power, an empty drive, a backup and explicit confirmation. Never disconnect the drive or switch off power during installation. Firmware binaries and helper programs are not distributed here. Catalogue metadata and its MIT license are in the firmware directory.

## Development

On Windows, use a current stable Rust MSVC toolchain and Windows build tools. Run these commands in the project folder.

```powershell
cargo build --locked
cargo fmt --all --check
cargo clippy --locked --tests --bin MKVCraft -- -D warnings
cargo test --locked
.\target\debug\MKVCraft.exe --firmware-self-test
```

The diagnostic returns zero on success and refuses extra arguments. Ordinary tests exclude the optional physical-disc export. That test needs DISC2MKV_TEST_DISC and optionally MKVCRAFT_TEST_KEYS set locally. Keep test media and databases out of Git.

The optional **mmbd** feature enables a diagnostic that checks standard installation directories for candidate library exports. It does not call a disc API or provide a fallback for opening discs.

### Linux development

Use current stable Rust, a C compiler and the usual X11 and Wayland development packages. Run `cargo test --locked`, then `cargo build --release --locked`. Run `target/release/MKVCraft --firmware-self-test` for the offline checks. For x86-64 packages run `python3 packaging/linux.py` with Python 3.11+ and libzstd installed. This packages the release binary without downloading additional components. The Linux output and SHA-256 checksums are under **installers/Linux**.

## Windows packaging

With PowerShell 7 on Windows x64, run `./packaging/Windows.ps1`. This builds the release executable, runs the offline checks, creates two MSI packages and a portable ZIP, and checks their embedded bytes before writing SHA-256 checksums. Outputs are unsigned. Test installation, upgrade and removal on a clean Windows machine before distributing a release. Run `./packaging/Notices.ps1` after dependency changes to refresh the Windows and Linux dependency notices. The portable version uses the same user settings as the installed version.

New public file types and directories need an explicit entry in `.gitignore`. Review staged changes before committing. Do not submit keys, discs, drive serial numbers, firmware dumps, logs or local settings in contributions or bug reports. Use only media and files you are authorized to use. MKVCraft is independent of drive manufacturers and external tool providers.
