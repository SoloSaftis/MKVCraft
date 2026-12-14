# DriveCraft in MKVCraft 0.4.0

**For educational purposes only.** The native Rust library runs in a separate MKVCraft window and process. This build supports file inspection, read-only backups and eligible previews. **Production writes are locked.** No drive and connection combination has completed physical write and recovery qualification.

## Use the application

1. Close any open source, remove the disc and close the empty tray. In the main window, select the drive and open **Firmware**. MKVCraft pauses its drive monitor while the separate window is open. Close that window to return to the main application.
2. **Choose firmware** accepts a complete reviewed OEM TAR. The app checks the archive against the pinned catalogue, the LibreDrive UHD list and DriveCraft's strict transfer validator. A file can pass offline validation without being eligible for the connected drive. No flasher ZIP is required.
3. **Back up installed firmware** appears for a recognized Pioneer drive with an empty tray and a verifiable identity. Choose a private directory. The app creates a new folder with `original.tar`, `SHA256SUMS` and `README.txt`. A completed read does not guarantee restoration. Never share drive backups.
4. Personal compares the drive with the embedded collection. A verified unsupported state and a unique nearest higher eligible revision allow automatic read-only preparation. It never selects a downgrade, a cross-model package, an ambiguous target or a target for a working drive. A failed preview requires review. No automatic retry or write occurs.
5. In Personal, if the captured kernel and application images both match a reviewed package for the installed revision, DriveCraft preserves that original archive. Otherwise the archive is reconstructed from the read data and may lack the original signature. Keep the provenance note and checksum with it.

Windows x64 uses the separately verified MakeMKV diagnostic for live LibreDrive evidence. This diagnostic has no role in transferring firmware. Linux builds include the SG_IO backend for native access. File checks and backup support require no external flasher. Linux lacks the verified live LibreDrive and mains-power checks, so the app cannot authorize an update there. Missing access, hardware evidence or a supported connection must stop the operation. Do not run the desktop as root.

## Maintainer checks

- `crates/drivecraft` contains the supplied library, platform modules, digest metadata and tests. Its standalone command parser and screenshot viewer are excluded. Keep the catalogue digest and Pioneer digest list synchronized through review. The firmware binaries stay outside Git.
- `src/drive_tools.rs` controls the isolated window, drive selection, progress and consent. `src/firmware.rs` enforces the host policy, exact selection, session lock, backup verification, expiry, power and post-install checks. No MCP or chat command authorizes device changes.
- Use `cargo test --workspace --release --locked` and `cargo clippy --workspace --all-targets --release --locked --all-features -- -D warnings`. Run `cargo fmt --all --check`. The application self-test is offline. Do not enable all ignored application tests together. Some require physical hardware and operator approval.
- For the optional offline sweep set `DRIVECRAFT_CATALOG` to the source catalogue and `DRIVECRAFT_INVENTORY` to the local archive root. Run `cargo test -p drivecraft --locked --release --test inventory -- --ignored` and `cargo test -p mkvcraft --locked --release reviewed_transfer_inventory -- --ignored`.
- For the in-memory Pioneer test, set `DRIVECRAFT_SIMULATED_ORIGINAL` and `DRIVECRAFT_SIMULATED_TARGET` to two independently verified, compatible paired packages from the same model directory. Both releases must be available there. Run `cargo test -p drivecraft --release --locked --lib simulated_backup_roundtrip -- --ignored`. It checks that preview emits no writes, then verifies backup, forward transfer and restoration with an in-memory drive. It does not contact hardware.
- Run the separately ignored physical read test only with explicit approval, an empty drive and a new private destination. The test requires the expected selector, model and revision and checks LibreDrive before and after. Do not record sensitive identifiers in Git.
- Before any production write is qualified, require controlled evidence for that exact platform, connection, starting revision and target digest. Include real backup verification, restart, readback, LibreDrive status and recovery testing on dedicated hardware. Review failure handling and the approval boundary separately. A successful simulation or physical backup alone cannot qualify a transfer.

For dependencies, packaging and recovery see the [maintainer handover](MAINTENANCE.md).
