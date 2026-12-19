# Maintainer handover

**For educational purposes only.** Use [project rules](../AGENTS.md) for every change. For installation without compilation use [Downloads](DOWNLOADS.md) or the [Linux transfer guide](LINUX.md).

See [DriveCraft](DRIVECRAFT.md) for the native engine, test fixtures and hardware qualification requirements.

See the [Apple Silicon developer plan](MACOS.md) for the Mac preview, native checks and remaining hardware work.

## Identify the edition

| Edition | Source | Installed app | Embedded firmware |
| --- | --- | --- | --- |
| Public | This checkout | MKVCraft, Linux `mkvcraft` | None |
| Personal | Separate `MKVCraft-internal/Local/Development/MKVCraft` | MKVCraft Personal, Linux `mkvcraft-personal` | Reviewed subset plus the local index |
| Optional Windows offline pack | Public checkout with local manifest and `-OfflinePack` | MKVCraft Offline | Only matching reviewed files from that manifest |

The Windows offline pack lacks Personal's full inventory search and extra MCP tool. A checkout of either repository alone cannot reproduce the owner's Personal edition. Never publish an offline build. Keep backup copies of verified installers before repackaging because package scripts replace files with matching names.

## Find the relevant code

| Area | Files and checks |
| --- | --- |
| Startup, window, settings | `src/main.rs`, `ui.rs`, `settings.rs` and `uitest.rs`. Check launch arguments, first run and shared settings. |
| Disc and file input | `src/source.rs`, `linux_drive.rs`, `udf.rs`, `vfs.rs` and `bd.rs`. Test missing permissions and malformed input. |
| Read benchmark | `src/benchmark.rs`, `benchmark_ui.rs` and the read loop in `rip.rs`. Test exact byte counts, cancellation, retries, invalid ranges, standalone window and setup smoke test with generated files only. |
| Output | `src/select.rs`, `rip.rs`, `ts.rs` and `mkv.rs`. Test selected tracks, collisions and cancellation. |
| AI and MCP | `src/ai.rs`, `ai_ui.rs`, `mcp*.rs` and `tests/mcp.rs`. Check default denials, path containment, cancellation, network grants and secret handling. |
| Drive support | `src/drive_tools.rs`, `firmware.rs`, `firmware_archive.rs`, `build.rs` and `firmware/*.tsv`. Review model, revision, platform, destination, origin, length and hash together. |
| Packaging | `packaging/`, `Cargo.toml`, `Cargo.lock`, `THIRD-PARTY.txt` and the catalogue license. Inspect identities, startup commands, icons, payloads and notices. |

## Tools to obtain

- Use [Git](https://git-scm.com/downloads) and current stable [Rust via rustup](https://rustup.rs/) with `rustup component add rustfmt clippy`. Use the locked graph. Cargo may need the network on the first build. Fetch in advance with `cargo fetch --locked` for offline work.
- Windows x64 needs [Microsoft C++ build tools](https://learn.microsoft.com/en-us/cpp/overview/acquire-msvc) with Desktop development with C++, Windows SDK, the Rust MSVC toolchain and [PowerShell 7](https://learn.microsoft.com/en-us/powershell/scripting/install/install-powershell-on-windows).
- On Linux install the distribution's C compiler, linker, pkg-config, X11, xkbcommon and Wayland development libraries, graphics driver and desktop portal. Packaging needs [Python 3.11+](https://www.python.org/downloads/) including tomllib and [libzstd](https://github.com/facebook/zstd/releases). Use the distro packages when possible. Install binutils for local setup and desktop-file-utils to validate launchers.
- For release checks use [Gitleaks](https://github.com/gitleaks/gitleaks/releases), [GitHub CLI](https://cli.github.com/) and optionally [FFmpeg](https://ffmpeg.org/download.html) for decoding test output. The packaged app needs none of these for normal exports. See [optional services and tools](DOWNLOADS.md#optional-components).

## Build and test

Start in the chosen source root. Confirm `git rev-parse --show-toplevel` and `git status -sb` before changes in a checkout. Personal source is an ignored directory inside the internal checkout. Never stage it. Use separate target directories and a trusted toolchain. Check local Cargo configuration and environment overrides.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --workspace --locked --all-features
cargo build --release --locked --all-features
```

Stop on failure and fix the cause. Include `--offline` once all locked dependencies are available. The optional mmbd feature is diagnostic only. The physical-disc test is normally ignored. Only run it with an authorized test disc, explicit direction and local settings described in [Development](../README.md#development). Never commit paths or keys.

### Windows

Use a fresh PowerShell 7 session in the intended source tree.

```powershell
Remove-Item Env:MKVCRAFT_BUNDLE_FIRMWARE -ErrorAction SilentlyContinue
Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
./packaging/Windows.ps1
```

Use the packaging script's fresh build for release checks. It verifies edition and version, exercises offline diagnostics and checks the installer payloads. Public output goes to `installers`. Personal output goes to `Local/My Versions/Windows`. Verify the hashes and test CurrentUser and AllUsers installs separately in clean environments. Check the blue disc icon, Start entry, portable launch, upgrade and uninstall. Keep signed and unsigned artifacts clearly identified.

### Windows portable ZIP from Linux

The 0.4.17 and 0.4.18 portable ZIPs were cross-compiled on Linux with [llvm-mingw](https://github.com/mstorsjo/llvm-mingw/releases) on `PATH` and `rustup target add x86_64-pc-windows-gnullvm`. Remap the home and source folders so no local path is embedded. Run the self-test under Wine and test on Windows before relying on it. `packaging/bundle.py` adds the publisher's unmodified `Setup_MakeMKV_v2.1.0.exe` from `packaging/vendor` after checking its pinned hash.

```sh
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/build/mkvcraft" \
  cargo build --release --locked --target x86_64-pc-windows-gnullvm
python3 packaging/bundle.py windows target/x86_64-pc-windows-gnullvm/release/MKVCraft.exe \
  packaging/vendor/Setup_MakeMKV_v2.1.0.exe MKVCraft-Public-0.4.18-Windows-x64-Portable.zip
```

Use the same remap flags for Linux release builds.

### Linux

Use the Linux source tree itself, preserving case. Run the following in each chosen source root. Keep a separate Cargo target directory per edition. Copied build caches can make an integration test launch another edition’s executable. Confirm the MCP tool list and embedded package count before packaging. Use a clean shell without Windows build flags.

```sh
unset CARGO_TARGET_DIR CARGO_ENCODED_RUSTFLAGS MKVCRAFT_BUNDLE_FIRMWARE
cargo build --locked --release --all-features
./target/release/MKVCraft --firmware-self-test
python3 packaging/linux.py
```

Place the publisher's original `makemkv-bin-2.0.0.tar.gz` in the ignored `packaging/vendor` first. The script checks its pinned SHA-256 and ships it unmodified under `usr/share/mkvcraft`. Set `MKVCRAFT_PKGREL` for a rebuild of the same version. Public output goes to `installers/Linux` and Personal to `Local/My Versions/Linux`. Verify `sha256sum -c SHA256SUMS` from the output folder. Inspect each package's contents and compare the installed executable to the release build. Test desktop launch and removal on each supported distribution. Run [per-user setup](LINUX.md) from the public checkout. The setup helper expects specific versions and package layouts. Review those constants and tests when versions change.

## Personal edition

If the backup exists, restore the sibling folder layout in [Linux setup](LINUX.md). Keep the private source's own `build.rs`, `src/library.rs`, tests, notices and packaging. Confirm `../../Firmware/Library.json` and all referenced files exist relative to that source root. Use `pwsh -File ./Development/Reindex.ps1 -Check` from `Local` on Windows or the Linux setup check with `--verify-library` before rebuilding. Run the checks above inside the private source tree. The index is compiled into the application. An archive edit alone does not refresh installed versions.

If building your own equivalent from public source, you must supply the additional code and authorized data yourself. Use these acceptance criteria.

1. Create an isolated private copy. Give it separate installer identities, install paths, menu labels, package names and tests. Keep the public app firmware-free.
2. Organize the local archive by manufacturer and model. Use a schema-1 JSON object with a `records` array. Each record has `brand`, `vendor`, `model`, `revision`, `platform`, `destination`, `origin`, `sha256`, `bytes` and a relative `path`. Reject traversal, links, duplicate paths, unexpected files, length mismatches and altered hashes. Original file names are hints only.
3. Use the full inventory only for recognition. Cross-check the exact reviewed OEM identity against both [catalogue](../firmware/catalog.tsv) and [allowlist](../firmware/libredrive.tsv). Only matching reviewed entries can appear as candidates or embedded payloads. Preserve [all drive checks](../README.md#firmware). A working drive stays unchanged.
4. Expose read-only model search, file hash checks and offline verification. Enforce input grants for the Personal MCP `firmware_database` file option. Test a denied path, archive-only match, unknown file and reviewed match. The reference build has 849 indexed files, 58 reviewed packages and 25 MCP tools. Public has 24 tools and zero embedded packages.
5. Review public fixes individually against the private implementation. Keep private changes, media and installer output out of the public checkout. Preserve previous installers and a separate encrypted backup.

## Review and release

- Exercise a small authorized sample with multiple tracks. Scan, select, save to a new folder and decode the result. Check a refused overwrite, cancellation and missing input. Verify MCP denies ungranted actions. Test chat with a controlled endpoint and a failed connection. Review screenshots for paths, credentials and identifying information.
- Run each edition on native Wayland with X11 disabled under both Mutter and KWin. Check the desktop file ID, window controls and child close. Test X11 separately. Validate all native formats using their own package managers in disposable systems, including removal. Confirm both SHA-256 digests with `rpm -Kv`. Plain archive extraction does not exercise package policy.
- For setup changes, run `python3 tests/setup_linux.py` on Linux with the trusted public DEB and its manifest in place. The tests use temporary home directories. Then test both editions together in a disposable profile. Run checks before installation, repeat installation and validate the desktop entries. Missing packages, duplicate checksum entries, changed bytes, symlink destinations and conflicting files must fail without replacing files.
- After dependency changes, fetch locked dependencies for both target triples and run `./packaging/Notices.ps1` in PowerShell 7. Review upstream terms, retained notices and the diff. The catalogue license does not cover firmware payloads.
- Review `git diff --check`, `git diff --cached --check`, `git diff --cached --stat` and the actual staged diff. Run `gitleaks git --redact --log-opts="--all" .` after committing. Scan only reviewed release material. Check the branch, remote owner, repository visibility and authorization before pushing. Never rely on ignore rules alone.
- Publish only after explicit approval. Use a clean public build from the intended commit. Verify `firmware_library` returns no embedded images. Inspect extracted files and hashes for each package. Release only reviewed public packages, checksum manifest and artwork. Verify the uploaded hashes against local originals and record the commit, tag, checks and remaining platform gaps.
- For a regression, stop distribution, record affected versions, restore the prior verified app and settings, and revert the faulty source in a new commit. Do not rewrite shared history. If a credential escaped, revoke it before remediation. Never try to repair an app regression by changing drive firmware.
