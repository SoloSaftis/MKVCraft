# MKVCraft for Apple Silicon

Engineering plan based on 0.4.8. No Mac release is available yet. This plan covers Public and Personal. A first file-based build is a developer milestone. A working optical-disc backup on physical Apple Silicon is a release requirement.

## Optical preview checkpoint

Both editions contain a native Rust backend for Apple Silicon. The backend is ready for hardware testing. No macOS application has been linked or launched yet.

| Area | Implementation | Remaining test on Mac |
| --- | --- | --- |
| Physical drives | IOKit enumerates optical services, including empty drives. A session selector is independent of the disc. | Compare model, revision, tray and media events with System Information, including two identical drives. |
| Mounted sources | Read-only UDF and CD9660 volumes appear separately. Physical selections require a unique matching device. File and directory opens check the media generation. | Test Finder mount, removal, remount and an image with the same volume name. |
| Direct data reads | The scanner and benchmark use a verified optical node with 2048-byte sectors and checked capacity. No forced unmount, privilege change or raw device supplied by a user. | Test direct reads as a regular user, permission denial, an occupied drive and an authorized disc. A mounted folder remains an alternative when raw access is unavailable. |
| Tray | DiscRecording receives explicit eject and close requests. MCP requires existing drive and tray grants. | Check successful and denied requests, including slim drives that require manual closure. |
| LibreDrive | Optional Mac MakeMKV 2.1.0 diagnostic with fixed arguments. Device identity, firmware and drive-specific status must agree. | Compare the nine fields with MakeMKV on an empty tray and with media. Validate actual helper output and macOS permissions. |
| Desktop | Metal preferred, Finder drag and drop, Command-O, Application Support, Movies and free-space checks. | Test launch, Retina layout, focus, export, cancellation, sleep and reconnect. |
| Firmware | Offline catalogue and warnings. Native firmware writes and captures are disabled on Mac. | Separate hardware qualification would be required. A Linux transfer cannot qualify macOS. |

### Dry runs on Linux

- Public and Personal passed Rust checks and Clippy for aarch64-apple-darwin. Clang and Zig 0.15.2 headers were used for cross-checking. Rust emitted arm64 Mach-O objects for both apps. Neither object is an executable.
- Public passed 155 Linux tests and Personal passed 156. Each suite skipped 19 opt-in cases. Both Windows targets passed Cargo check.
- Synthetic tests covered identical drives, stale selection, duplicate or mismatched status, drive replacement during a diagnostic, invalid device names, sector boundaries and volume reuse. A separate local harness substituted simulated IOKit and DiscRecording functions to exercise Rust registry traversal, type checks, reference release and tray error paths without touching a device.
- The Mac helper files passed the integrity check against the 2.1.0 distribution. Static inspection confirmed the arm64 architecture, companion libraries and service identifier format. No MakeMKV Mac binary ran. The actual output may vary with hardware, helper settings and available local support data.
- The repeat review also covered invalidated IOKit iterators, duplicated service IDs, a swap before the diagnostic query, mount selection by folder, and a tampered or linked copy of a companion library.
- No real Mac, physical disc read, tray action or firmware transfer was used in these checks.

### References and scope

The [FreeMKV AppKit shell](https://github.com/freemkv/freemkv/blob/89a534fdd824a61aa77a334ca9babd3e872bf8e7/src/mac.rs) and [libfreemkv Mac transport](https://github.com/freemkv/libfreemkv/blob/61fa081c3b183eeeea4842c01d7e37597d882f87/src/scsi/macos_shim.c) informed the review of desktop behavior and optical-service discovery. MKVCraft uses its own Rust implementation and existing egui interface. The Mac transport does not take exclusive control or send vendor write commands. See [Apple's disk header](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/disk.h) for the block size and block count queries.

The [MakeMKV purchase page](https://www.makemkv.com/buy/) covers licensing. Obtain the optional Mac app separately from [MakeMKV downloads](https://www.makemkv.com/download/). The [publisher's checksum file](https://download.makemkv.com/download/makemkv-sha-2.1.0.txt) identifies the reviewed disk image. MKVCraft checks the unmodified universal makemkvcon, libdriveio.dylib, libmakemkv.dylib and libffm.dylib under /Applications/MakeMKV.app/Contents/MacOS. Other versions require a new review. Do not disable Gatekeeper or change global device permissions. No third-party executable is bundled.

### Build on a Mac

Use Xcode Command Line Tools, current stable Rust with the Apple Silicon target, and Python 3. From the extracted source root run the following.

```sh
rustup target add aarch64-apple-darwin
python3 packaging/macos.py --check-inputs
python3 packaging/macos.py
open target-macos/MKVCraft.app
```

The script runs the workspace tests and the bundled offline self-test. It builds a local ad-hoc signed app, checks arm64 and verifies the signature. It does not submit files to Apple or GitHub. The preview icon is resized from a 256-pixel PNG. Use a high-resolution source before distribution. Personal builds use the private tree and the separate --personal flag. Keep the existing private folder layout. Never include Personal packages in a public release.

### First physical test

Run these separately from the build. Use the corresponding bundle name for Personal. Close other optical apps and first compare the empty drive against System Information. The first command only verifies the helper. The last two query connected drives. The drive listing can contain private serial numbers and volume labels. Do not share unredacted output.

```sh
exe="target-macos/MKVCraft.app/Contents/MacOS/MKVCraft"
"$exe" --check-libredrive
"$exe" --drives
"$exe" --drive-info
```

Open a known folder and an ISO before inserting an authorized physical test disc. Test the physical Source entry and the independent mounted-volume option. Verify track selection, short export and read benchmark before full backup. Compare playback and output checksums with the same source and settings on Linux. Repeat separately on UHD. LibreDrive enabled alone does not demonstrate a working UHD backup. Stop if media identity changes, a diagnostic disagrees or the OS denies access.

## Proposed scope

Build native Rust for [aarch64-apple-darwin](https://doc.rust-lang.org/rustc/platform-support/apple-darwin.html) with eframe, wgpu and Metal. Start testing with a macOS 14 deployment target and a current macOS installation. Only advertise versions tested on hardware. Retain the shared parser, export engine, database updater and safety checks. Keep the existing Linux and Windows release paths green. Defer Intel and universal binaries.

## Implementation order and exit criteria

1. **Build and platform basics.** Check both dependency graphs and compile all targets. Fix platform assumptions in settings, free space, file selection and diagnostics. Store preferences, benchmarks, downloaded languages and firmware library under the user's Library/Application Support/MKVCraft. Suggest Movies for output. Keep data outside the signed bundle. Test paths with spaces, non-ASCII text and missing home, denied access and nearly full volumes. On a Mac, verify an arm64 executable, Metal rendering, Retina scaling, keyboard shortcuts, drag and drop, native file dialogs and frontmost AI setup.
2. **Prove the drive route early.** Exercise the read-only prototype on an Apple Silicon Mac. Evaluate [DiscRecording DRDevice](https://developer.apple.com/documentation/discrecording/drdevice) and IOKit for empty optical devices and [Disk Arbitration](https://developer.apple.com/documentation/diskarbitration) for volume events. Compare actual identity, media state, mount and sector access under an ordinary account. Record permission failures and supported capabilities. A mounted folder alone cannot prove raw access. If macOS owns the device, offer the mounted path and clearly identify unavailable operations. Do not silently request elevated privileges.
3. **Files and services.** Open an authorized test BDMV folder and ISO, compare titles, stream selection, chapters, subtitles, duration and output hashes with Linux. Verify full backup, MKV export, low disk space, interrupted reads, cancellation and collision handling. Exercise multilingual database consent, update all installed languages, changing selections, failed-download rollback and reload. Test About, license search, chat setup, saved preferences and MCP stdio from the bundle. Verify off-by-default grants, redacted logs, path containment and no firmware controls in MCP or chat.
4. **Disc workflow.** Verify discovery in the source list and compare hardware and image workflows. Handle empty tray, disc arrival, removal, sleep/wake, identical drives and remounts. Prefer a validated mounted BDMV folder. Support direct UDF only after optical identity, capacity and aligned reads are verified. Test the read benchmark, backing up and exporting a title on a real Blu-ray and a UHD disc separately. Compare with a known-good read. Test a direct USB connection and a hub. Do not assume every bridge works. Offer eject only on explicit user action with no active job.
5. **DriveCraft and LibreDrive.** Keep offline catalogue, warnings, package checks and progress portable. Verify the separately supplied diagnostic, its timeout and missing-tool behavior on a Mac. Require matching live identity. Distinguish absent helper, denied access, unsupported drive and empty tray. Validate read-only backup with explicit hardware permission. Firmware writing is a separate qualification project. Linux evidence cannot authorize a Mac write. Require Mac-specific transfer, recovery and UHD preservation evidence for each configuration before considering it. Never enable writes to meet a release date.
6. **Distribution.** Create separate .app identities, Info.plist files, icons, notices and signed DMGs. Keep Personal inputs and artifacts local. Build public artifacts from a clean archive with an empty firmware inventory. Add a public macOS arm64 build/test job after review. Keep signing credentials away from pull requests. Use Developer ID, hardened runtime and [Apple notarization](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution). Staple, verify signatures and Gatekeeper, inspect contents, compute SHA-256 and test a quarantined download on a second account. Test upgrade and rollback with existing data. Publish only after authorization.

## Pseudocode

### Drive discovery and opening

```text
on launch, refresh, wake or device event:
    coalesce events on a worker outside the UI thread
    enumerate physical optical devices, including empty trays
    join mounted volumes by device ancestry, never by display name
    publish a snapshot with device identity, media generation and capabilities
    invalidate previous selection if the match becomes ambiguous

open selected disc:
    revalidate identity and media generation against a fresh snapshot
    if mounted BDMV is readable, open it with OsFs
    otherwise require a verified optical device and a supported read-only backend
    open without following links, validate the opened handle and media size
    read aligned sectors through Image and UdfFs
    if media changes, stop and mark the output incomplete
    on access denial, explain the affected operation and offer folder input
```

### Export and diagnostics

```text
export selection:
    check destination, capacity and existing output before creating files
    stream selected tracks and publish progress from measured bytes
    on cancellation or error, preserve existing files and release the drive
    finalize and verify the result before reporting success

refresh drive information:
    start with unknown status and record the selection generation
    query supported device properties and optional verified helper
    discard stale responses after selection or media changes
    show a conflict if the device and diagnostic disagree
    offer only actions supported by the current platform and evidence
```

## Native validation checklist

Run from each edition's own source tree on Apple Silicon with Xcode Command Line Tools and Rust installed. Use a separate target directory for each edition.

```sh
uname -m
rustup target add aarch64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=14.0
export CARGO_TARGET_DIR="$PWD/target-macos"
cargo fmt --all --check
cargo check --locked --workspace --all-targets --target aarch64-apple-darwin
cargo test --locked --workspace --release --target aarch64-apple-darwin
cargo clippy --locked --workspace --all-targets --release --target aarch64-apple-darwin -- -D warnings
cargo build --locked --release --target aarch64-apple-darwin
app="$CARGO_TARGET_DIR/aarch64-apple-darwin/release/MKVCraft"
file "$app"
"$app" --firmware-self-test
```

Keep hardware checks separate from automated installation tests. Record chip, macOS build, app commit, connection model, media class, result and failure reason. Exclude serials, titles, paths, keys and private archives from shared reports. A cross-check from Linux cannot demonstrate launch, hardware compatibility, signing or Gatekeeper acceptance.

## GitHub Actions preview

The Apple Silicon preview workflow runs on pushes to main or by manual dispatch. It checks for a native arm64 host, runs the locked release tests and offline self-test, and verifies the ad-hoc signature again after extracting the app ZIP. Download the artifact within seven days. This developer preview has no Apple notarization. Real drive testing is still required.
