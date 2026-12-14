# MKVCraft

MKVCraft is a Windows desktop app for backing up Blu-ray discs and saving selected titles as MKV files without re-encoding. It reads compatible 4K discs, disc folders and images. It uses the title and cover stored on the disc when available.

## Getting started

1. Choose the current-user installer for a personal installation, the all-users installer for a shared PC, or extract the portable ZIP. Use one option at a time.
2. Open the disc. Check the drive information and scan results. For protected media, use **Disc keys** to choose your own authorized database. No keys are included. Unprotected media works without a database.
3. Select the titles, audio tracks and subtitles to save, choose a destination and select **Save titles**. Use **Back up** for a folder copy.
4. Check the saved files before storing the original. Try a sample and verify playback on the intended player.

The app saves settings in the current user's profile. On the first run it can reuse settings from Disc to MKV. The database path is stored locally. The update button checks a publication date and does not install a database or send disc identifiers. Opening the external website uses your browser.

## Firmware

Start with **Firmware → Run offline safety tests**. The diagnostic uses synthetic drives. It does not perform an update or prove that a particular device can be flashed. Drive information depends on an optional supported installation of the diagnostic utility. Missing or unrecognized evidence blocks updates.

Only use the firmware feature when necessary. Changing firmware can disable features or permanently damage a drive. Hardware writes are experimental. The program requires a matching OEM image, a verified helper, stable AC power, an empty drive, a backup and explicit confirmation. Never disconnect the drive or switch off power during installation. Firmware binaries and helper programs are not distributed here. Catalogue metadata and its MIT license are in the firmware directory.

## Development

Use a current stable Rust MSVC toolchain and Windows build tools. Run these commands in the project folder.

```powershell
cargo build --locked
cargo fmt --all --check
cargo clippy --locked --tests --bin MKVCraft -- -D warnings
cargo test --locked
.\target\debug\MKVCraft.exe --firmware-self-test
```

The diagnostic returns zero on success and refuses extra arguments. Ordinary tests exclude the optional physical-disc export. That test needs DISC2MKV_TEST_DISC and optionally MKVCRAFT_TEST_KEYS set locally. Keep test media and databases out of Git.

## Packaging

With PowerShell 7 on Windows x64, run `./packaging/Windows.ps1`. This builds the release executable, runs the offline checks, creates two MSI packages and a portable ZIP, and checks their embedded bytes before writing SHA-256 checksums. Outputs are unsigned. Test installation, upgrade and removal on a clean Windows machine before distributing a release. Run `./packaging/Notices.ps1` after dependency changes to refresh the Windows dependency notices. The portable version uses the same user settings as the installed version.

Do not submit keys, discs, drive serial numbers, firmware dumps, logs or local settings in contributions or bug reports. Use only media and files you are authorized to use. MKVCraft is independent of drive manufacturers and external tool providers.
