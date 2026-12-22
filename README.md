# <img src="packaging/mkvcraft.png" width="42" alt=""> MKVCraft

[Linux downloads](#linux-installation) · [Windows downloads](https://github.com/SoloSaftis/MKVCraft/releases/tag/v0.4.18) · [Disc keys and KEYDB.cfg](docs/keys/README.md) · [AI chat](#ai-chat) · [Connect an AI client](#connect-an-ai-client) · [Firmware checks](#firmware)

MKVCraft is a Windows and Linux desktop app for backing up Blu-ray discs and saving selected titles as MKV files without re-encoding. It reads compatible 4K discs, disc folders and images. It uses the title and cover stored on the disc when available.

**For educational purposes only.** Use only media and software you are authorized to use.

- [Downloads and first run](docs/DOWNLOADS.md) covers the app and optional tools.
- [Linux setup for both editions](docs/LINUX.md) includes a prompt for Codex and instructions for a local Personal build.
- [Maintainer handover](docs/MAINTENANCE.md) and [project rules](AGENTS.md) cover changes, testing and releases.

![MKVCraft in dark mode showing a 1080p video and English and Norwegian audio tracks](docs/screenshots/titles.png)

## Getting started

To run the app from this checkout, follow the [development instructions](#development) and run `cargo run --locked`. If you already have a package, use the installation instructions below.

1. On Linux, follow the instructions below. On Windows, choose the current-user installer for a personal installation, the all-users installer for a shared PC, or extract the portable ZIP. Use one option at a time.
2. Open the disc. Check the drive information and scan results. For protected media, see [Disc keys and KEYDB.cfg setup](docs/keys/README.md). No keys are included. Unprotected media works without a database.
3. Select the titles, audio tracks and subtitles to save, choose a destination and select **Save titles**. Use **Back up** for a folder copy.
4. Check the saved files before storing the original. Try a sample and verify playback on the intended player.

The app saves settings in the current user's profile. On the first run it can reuse settings from Disc to MKV.

## Disc keys

The [AACS key database guide for Blu-ray and UHD discs](docs/keys/README.md) covers selecting a local [KEYDB.cfg](docs/keys/README.md#2-select-the-file) on Windows or Linux and [troubleshooting missing keys](docs/keys/README.md#troubleshooting). MKVCraft stores the file location locally. The optional update check compares dates. **Check all languages** checks 16 archive dates. **Download and manage languages…** updates installed editions and lets you choose additional ones after confirmation. No disc identifiers are sent.

External reference · [FindVUK Online Database](https://fvonline-db.bplaced.net/)

## Output and preferences

In **Settings → Video**, choose the default output folder and the minimum title length. Lower the limit before opening a disc if you want to keep short extras.

![Light theme showing the destination options and the minimum title length](docs/screenshots/settings.png)

The screenshots use a synthetic video with two audio tracks. When two selected titles would have the same filename, MKVCraft adds a suffix. The desktop app asks before replacing existing files. The command-line save operation refuses to overwrite them.

## Drive benchmark

Open **Benchmark** in the menu bar to measure local read speed in a separate window. Insert a data disc and select **Run disc test**, or use **Test a file** with a large file on the mounted disc. Stop other copies first. The file test also works on a hard drive or SSD. It measures the entire file access path and can include cached data.

- **Quick sample** reads up to 128 MiB in each of three regions. **Full read** reads the entire source sequentially. Start, middle and end refer to logical offsets. Only enter layer start sectors if independently known, using 2,048-byte sectors and excluding zero.
- Average MB/s includes seeks and retries. Peak uses completed intervals of at least a second. A dash indicates insufficient data. Read errors and retries are visible to the application. The drive may retry internally. On Linux a detected USB link rate is a theoretical ceiling and cannot diagnose the cause of a slowdown on its own.
- **Stop** takes effect once the current system read returns. Only completed window tests enter the last ten results in `benchmarks.json` beside the settings. Comparisons match source description, capacity, mode and ranges. They cannot establish disc identity. Use the same medium, port and cache conditions. The history contains no file paths, disc labels or serial numbers.
- Copy and backup progress show source bytes, recent speed, average, peak, errors and retries. These include time spent processing the copy. Output verification adds no source bytes. Use a full read for a separate baseline.
- For a read-only file test with JSON output run `mkvcraft --benchmark-file "/path/to/sample.iso" --full`. Omit `--full` for sampling. This command does not save history.

A benchmark cannot predict remaining drive life, verify LibreDrive or qualify a firmware change. Raw access may be unavailable on some drives, media or operating systems. Use a file on a mounted disc when possible. Never run the desktop application as root.

## AI chat

Select **AI chat**. If you have no valid model configured, the main window opens **Settings → AI** first. With a configured model, Chat opens separately. Choosing **AI settings** from Chat temporarily hides the chat window while you edit the connection.

1. Pick a provider or enter a trusted OpenAI-compatible base URL. Ollama and LM Studio run locally when you have installed a server and loaded a model. Remote servers require HTTPS. Use a base address without credentials or a query string.
2. For a hosted service, paste your own API key in the masked field. A blank field uses the environment variable shown for that exact preset, if available. MKVCraft saves the address and model ID. Pasted keys last only for this app session.
3. Select **Load models** to contact the server and choose an available model, or enter a chat model ID manually. Select **Save and open chat**.
4. Type your question and press **Send** or **Ctrl+Enter**. Use **Stop** to discard an unfinished answer. The provider may continue processing a request already sent.

![AI settings with a local Ollama example](docs/screenshots/ai.png)

![Separate MKVCraft chat window with starter questions](docs/screenshots/chat.png)

Chat sends a short instruction and the conversation to your chosen provider. Up to 20 recent turns are kept in memory, subject to size limits. **New chat**, changing the connection or closing the chat window clears the conversation in the app. Providers may retain messages and charge for use. Chat does not automatically inspect discs, attach logs or run commands. Never share secrets or rely on a model to approve a firmware change. For automation with explicit permissions, use the separate MCP server below.

Provider presets and streaming support were adapted from [Craft Anything](https://github.com/storytold/craft-anything) under its [MIT license](packaging/craft-anything-MIT.txt).

## Connect an AI client

Choose **Help → Connect an AI client**. Select only the folders and permissions you need, then use **Copy MCP configuration**. Merge the server entry into your trusted client's settings and reconnect. The copied text contains local paths.

![MKVCraft's local AI client setup with optional permissions turned off](docs/screenshots/mcp.png)

The client starts `MKVCraft --mcp` over standard input and output. There is no listening port. For clients that accept JSON, this example starts with all optional permissions off. Replace the executable path with your installation location.

```json
{
  "mcpServers": {
    "mkvcraft": {
      "command": "C:\\Apps\\MKVCraft\\MKVCraft.exe",
      "args": ["--mcp"]
    }
  }
}
```

Start with `capabilities`. Add launch arguments only for the tasks you want to enable. Use existing absolute paths for two separate folders. Keep private files and links out of both, and avoid sharing folders that other users can modify.

| Task | Tools | Access |
| --- | --- | --- |
| Check local settings and support | `capabilities`, `probe_libmmbd`, `firmware_self_test`, `firmware_catalog`, `firmware_library` | Built in. The library tool lists embedded images only. |
| Inspect a disc or file | `scan`, `check_disc` | `--input DIR` for relative paths or `--allow-drives` for a detected optical drive |
| Export and track work | `save`, `backup`, `job_status`, `stop` | Exports also need `--output DIR`. Each job writes to a new subfolder. |
| Inspect or operate drives | `drives`, `drive_info`, `eject`, `close_tray` | `--allow-drives` for information. `--allow-tray` includes drive access and permits physical tray movement. |
| Check local firmware | `firmware_identify`, `firmware_import`, `firmware_extract` | Identification reads from input. Import reads a full archive from input and writes to output. Extraction needs a private offline build and output. |
| Use the network | `check_updates`, `firmware_sync` | `--allow-network`. Sync also requires an output folder. |
| Use the desktop | `open`, `screenshot`, `ui_test` | `--allow-ui`. Captures and tests also require output. The desktop can discover devices and show local settings, paths and drive details. |

For example, grant input and output, ask the client to scan `movie.ts`, select the desired title and tracks, then save them in a new folder. Poll `job_status` for the result. Pass the active job ID to `stop` to cancel it. Check for partial output before retrying. Treat media metadata as untrusted. Review what your client sends to its AI provider.

Firmware writes require the desktop safety checks and manual confirmation. There is no MCP tool for flashing, running shell commands or retrieving keys.

## Linux installation

Download one [MKVCraft 0.4.18 Linux release](https://github.com/SoloSaftis/MKVCraft/releases/tag/v0.4.18) package for an **x86-64** desktop with glibc 2.35 or newer. The app supports native Wayland and X11. Use a working graphics driver and a desktop portal for file dialogs.

| Distribution | Download | Install from the download directory |
| --- | --- | --- |
| Ubuntu, Debian | [DEB](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.18/mkvcraft_0.4.18-1_amd64.deb) | `sudo apt install ./mkvcraft_0.4.18-1_amd64.deb` |
| Fedora | [RPM](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.18/mkvcraft-0.4.18-1.x86_64.rpm) | `sudo dnf install ./mkvcraft-0.4.18-1.x86_64.rpm` |
| Arch Linux, CachyOS | [Arch package](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.18/mkvcraft-0.4.18-1-x86_64.pkg.tar.zst) | `sudo pacman -U ./mkvcraft-0.4.18-1-x86_64.pkg.tar.zst` |

The packages are unsigned. Before installing, download [SHA256SUMS.txt](https://github.com/SoloSaftis/MKVCraft/releases/download/v0.4.18/SHA256SUMS.txt) into the same directory and run `sha256sum --ignore-missing --check SHA256SUMS.txt`. Confirm **OK** for the exact package you chose. See [download verification](docs/DOWNLOADS.md#verify-your-download).

Launch **MKVCraft** from the application menu in your regular account. The program looks for optical drives such as /dev/sr0. Select **Open disc** to read a mounted disc or use direct UDF access. If permission is denied, mount the disc in your file manager and choose **Open disc folder**. Unmount it before ejecting it. You can remove the package named **mkvcraft** with the same package manager.

Linux includes native DriveCraft file checks and the SG_IO backend. Version 0.4.3 introduced [live LibreDrive reporting on Linux](docs/LINUX.md#live-libredrive-verification) with a separately installed native MakeMKV 2.1.0 diagnostic. From 0.4.18 the packages include the publisher's unmodified MakeMKV 2.0.0 Linux archive. If the 2.1.0 diagnostic crashes, MKVCraft installs the [verified 2.0.0 helper](docs/LINUX.md#if-the-210-linux-diagnostic-crashes) from it for your account. Check graphics, file dialogs and drive access on your own computer. For a per-user install from transferred folders, follow the [Linux handover](docs/LINUX.md).

## Firmware

[DriveCraft setup and testing](docs/DRIVECRAFT.md) covers the native Rust engine. Open **Firmware → My drive** for an automatic recommendation. The window uses the full available width, with the report beside the recommendation on desktop screens and below it on narrow screens. **Library** lists reviewed revisions for your model. **Maintenance** provides offline checks and backups. No external flasher or tool ZIP is required. Production writes remain locked pending physical qualification. See the [experimental Linux exception for Pioneer 1.01 → 1.05](docs/DRIVECRAFT.md).

**Keep the installed firmware if LibreDrive works.** LibreDrive support and UHD reading are separate capabilities. Before considering an update, check the current [MakeMKV SDF data](https://forum.makemkv.com/forum/viewtopic.php?f=19&t=39869) and try a UHD disc you are authorized to back up.

MKVCraft limits targets to 58 OEM packages across 12 Pioneer model IDs. The [reviewed list](firmware/libredrive.tsv) pins a package hash, model, revision, platform and destination ID. Each entry has a matching [MakeMKV SDF listing](https://forum.makemkv.com/forum/viewtopic.php?p=79712#p79712) and belongs to a native UHD family in the [community drive guide](https://forum.makemkv.com/forum/viewtopic.php?t=19634). An SDF entry documents support with the appropriate software. It does not certify a TAR, prove that an update will enable a specific unit or guarantee UHD playback. The larger publisher inventory is used internally to identify installed revisions. New entries require review of both sources, a unique package identity and regression tests.

The desktop offers changes only for a physical drive reporting an explicit unsupported status with matching hardware evidence. Enabled, already listed and uncertain states block changes, as do downgrades and cross-model images. The same policy applies to the compatibility check before any write. General MCP catalogue results are documentation, not device-specific instructions.

Start with **Firmware → Maintenance → Run offline safety tests**. The diagnostic uses synthetic drives. It does not perform an update or prove that a particular device can be flashed. Drive information depends on an optional supported installation of the diagnostic utility. Missing or unrecognized evidence blocks updates.

Linux checks the installed model and revision against the catalogue automatically. A listed revision is a reference, not proof of live status. Only a confirmed unsupported drive with complete evidence can receive a suggested change. Windows can preview the closest eligible higher revision if the exact reviewed package is available.

Only use the firmware feature when necessary. Changing firmware can disable features or permanently damage a drive. The native transfer workflow requires qualified hardware, a matching OEM image, stable AC power, an empty drive, a verified backup and fresh explicit confirmation. Never disconnect the drive or switch off power during installation. Firmware binaries and helper programs are not distributed here. Catalogue metadata and its MIT license are in the firmware directory.

Open **Help → About → Third-party notices** to search by component or license. Select an entry to read the full text. **Back to notices** keeps your search.

### Firmware progress and upgrade review

Open **Firmware → My drive**. Review the release notes and risks before deciding whether a new version solves a problem you have. An enabled LibreDrive needs no upgrade for that feature. For the BDR-S12J-X, [Pioneer's release history](https://pioneer.jp/device/dev00001r_popup.html) lists stability improvements and an audio CD care mode for 1.05. It lists no specific improvement to HDR or UHD backups. [Pioneer warns that rollback is unavailable](https://jpn.pioneer/ja/support/pcperipherals/pc_software/bdr-s/).

A fixed status area shows elapsed time, the current operation and measured bytes per component. A full component bar does not mean an update has finished. Keep the drive connected through restart, readback and the final result. Linux can retain an older version after a drive reset. If a fresh device inquiry and the live MakeMKV report agree, the window shows that revision and blocks a repeat attempt while the system listing is stale.

### Offline library

Choose the library root once per session. New downloads, archive imports and offline extractions go into manufacturer and model folders, such as `Pioneer/BDR-S12JX/`. Published filenames are preserved. The app checks grouped packages first and can still find older files directly under the selected folder. It does not move or overwrite existing files. The current reviewed catalogue contains only Pioneer packages.

**My drive** shows later catalogue revisions when LibreDrive is enabled. Only the experimental Linux configuration described above offers a manual write. No hardware transition has been qualified in this release. A future upgrade of a working unit would require separate evidence of continued LibreDrive and UHD reading for the exact transition, in addition to recovery qualification. A final warning names the model and revisions and requires a separate confirmation after risk acknowledgement and typed consent. Cancel leaves the drive unchanged.

**Download UHD library** may transfer approximately 1.5 GB from the publisher. Only reviewed packages are saved. Allow 150 MB for those files. You can also import a [publisher archive](https://github.com/freemkv/marketing/blob/main/scripts/firmware-release.md) with the MCP firmware_import tool. Each TAR must match the size and SHA-256 in the built-in catalogue. An interrupted import can leave verified files behind. A checksum match alone cannot establish safety for a particular drive.

To use a local library from a checkout or portable copy, place the packages in **firmware/imported** beside **firmware/catalog.tsv** under the project or executable directory. Otherwise the app uses per-user storage. In **Library**, use **Choose library folder** to select a different directory. Keep the published TAR filenames intact.

## Development

On Windows, use a current stable Rust MSVC toolchain and Windows build tools. Run these commands in the project folder.

```powershell
cargo build --locked
cargo fmt --all --check
cargo clippy --locked --tests --bin MKVCraft -- -D warnings
cargo test --locked --workspace
.\target\debug\MKVCraft.exe --firmware-self-test
```

The diagnostic returns zero on success and refuses extra arguments. Ordinary tests exclude the optional physical-disc export. That test needs DISC2MKV_TEST_DISC and optionally MKVCRAFT_TEST_KEYS set locally. Keep test media and databases out of Git.

The optional **mmbd** feature enables a diagnostic that checks standard installation directories for candidate library exports. It does not call a disc API or provide a fallback for opening discs.

### Linux development

Use current stable Rust, a C compiler and the usual X11 and Wayland development packages. Run `cargo test --locked`, then `cargo build --release --locked`. Run `target/release/MKVCraft --firmware-self-test` for the offline checks. For x86-64 packages run `python3 packaging/linux.py` with Python 3.11+ and libzstd installed. This packages the release binary without downloading additional components. The Linux output and SHA-256 checksums are under **installers/Linux**.

## Windows packaging

With PowerShell 7 on Windows x64, run `./packaging/Windows.ps1`. This builds the release executable, runs the offline checks, creates two MSI packages and a portable ZIP, and checks their embedded bytes before writing SHA-256 checksums. Outputs are unsigned. Test installation, upgrade and removal on a clean Windows machine before distributing a release. Run `./packaging/Notices.ps1` after dependency changes to refresh the Windows and Linux dependency notices. The portable version uses the same user settings as the installed version.

For a private Windows build only, use the -OfflinePack switch with a local firmware/pack.sha256 manifest. Each line contains a SHA-256 digest, two spaces and a relative path under Internal Desktop Drives/ or Slim External Drives/. The optional Pioneer/ subdirectory is supported. Only files on the reviewed LibreDrive UHD list are eligible for embedding. The build verifies their checksums. Keep the manifest, binaries and installers/Offline directory private. Ordinary release builds disable bundling.

New public file types and directories need an explicit entry in `.gitignore`. Review staged changes before committing. Do not submit keys, discs, drive serial numbers, firmware dumps, logs or local settings in contributions or bug reports. Use only media and files you are authorized to use. MKVCraft is independent of drive manufacturers and external tool providers.

## Video Optimizer preview

Intel Quick Sync AV1 restores static HDR values in the temporary MKV before verifying the decoded frames. On Windows, if Intel VC-1 decoding fails its startup check, the CPU decodes the source and Quick Sync still encodes it. For 8-bit 4:2:0 VC-1 with a missing range and either BT.709 or entirely unspecified colour tags, the optimizer assumes limited range. The source summary shows this assumption. Missing primaries, transfer and matrix stay unspecified. For explicitly full-range 8-bit VC-1, CPU HEVC (x265) keeps full range. The optimizer checks the HEVC range tag and compares each decoded frame, including when FFmpeg reports the full-range format as yuvj420p. Check a sample before encoding the full file. FFmpeg generates missing VC-1 presentation timestamps before timing verification. Intel HEVC Quick Sync disables B-frames to prevent out-of-order decode timestamps across timing gaps. This can increase file size, so compare a sample first.

On Linux, the optimizer checks whether VAAPI can decode VC-1 on the selected GPU. If the check fails, the CPU decodes the video and the GPU still encodes it. Look for **CPU fallback** in the results. With SVT-AV1, explicit zero values for both HDR light levels are preserved in the output and checked against the source.

Choose **Video Optimizer** on the top menu or start the app with `--video-optimizer`. Its window runs independently. You can minimize it or close the main app. Cancel an active job before closing the optimizer.

### Requirements

Install a current FFmpeg build with ffprobe. Both programs must be in the same directory. They are separate downloads.

- On Windows, extract the portable app first. Copy ffmpeg.exe and ffprobe.exe from the same trusted FFmpeg distribution into the folder beside MKVCraft.exe or add their bin folder to PATH. The optimizer tests AMD Radeon, NVIDIA NVENC and Intel Quick Sync when available.
- On macOS, the app checks /opt/homebrew/bin and /usr/local/bin in addition to PATH. It probes Apple VideoToolbox for HEVC. AV1 requires a compatible encoder such as SVT-AV1.
- On Linux, use your package manager to install FFmpeg. GPU encoders use the displayed VAAPI render node. For this preview the destination must support hard links, such as NTFS, APFS or ext4. Use a local drive.

### Before committing to a long encode

1. Open an MKV and select a new destination. Keep the original for archival use. Existing files are never replaced.
2. Start with **Balanced**. AV1 can save space on compatible players. HEVC is a practical choice for many 4K TVs. If hardware decoding fails, clear the GPU decoding option. The encoder still uses the selected GPU.
3. In **Compare a scene**, enter a start time as HH:MM:SS, MM:SS or whole seconds, or move the slider. Choose 1–120 seconds and select **Create sample** (**Sample** in narrow windows) on the bottom bar. A new folder beside your chosen output holds **Original.mkv** and **Optimized.mkv**. The original excerpt uses stream copy, so both clips can begin slightly earlier at a keyframe. The report shows the measured start and length. Compare both clips in your player before choosing a quality level.
4. The sample runs the same frame and track verification as the full conversion. Only subtitle tracks with packets in the scene are tested. Chapter and attachment checks require the full copy. A single scene gives a rough size and time estimate.
5. Choose **Estimate size & time** (**Estimate** in narrow windows) for a broader estimate. The optimizer converts and verifies short scenes locally. It samples three positions for longer movies or one clip for short files. Results include copied audio and subtitles. The range reflects the scenes tested, not a guaranteed bound. The actual duration can change with scene complexity, load and disk speed. Changing encoder, quality or decoding clears the estimate.
6. Review free space and the estimated size. If a measured copy would grow, confirm that you still want it or change settings. Select **Optimize full movie** for the entire movie. The progress bar reports each stage separately.

Video compression is lossy. Keep the source for exact grain. Tagged JPEG and PNG covers are copied and checked by hash. Verification checks copied track packet hashes, timestamps, dispositions, chapters, frame timing, dimensions, bit depth and reported HDR values. The first AV1 packet is checked for explicit zero light levels if the first decoded frame omits them. Detected dynamic HDR, Dolby Vision, multiple movie streams and interlacing block conversion. Detection depends on FFmpeg and does not certify subjective quality or player compatibility.

### Reading the results

The preservation table separates planned checks, short samples and a full conversion. A sample does not verify all subtitle packets, chapters or attachments. Check the full conversion row before relying on the results. The hardware decoding row stays at Requested when the backend cannot confirm GPU decoding. Lossy video can change textures even when the reported resolution, bit depth and static HDR metadata match. A failed verification prevents publication.

### Disc information

Scroll down in the home screen’s Info panel below LibreDrive, or open the drive overview. Open folders, images and video files from the File menu or toolbar. Use Refresh after a media change if needed. The volume label and timestamp come from the UDF filesystem when readable. UDF capacity measures the extent through the last partition, not the size of the movie files or the physical maximum of the disc. Protection version and disc bus flags are read from the media independently of the drive flags. The physical profile and layer count depend on the drive and OS interface. Unavailable information is omitted or shown as unknown.

### Applying disc keys

In this local preview, **Apply** retries an open locked disc even if the database path is unchanged. The updater also retries after installing the active database. A readable disc keeps its title selections during an in-place update. An exact disc ID takes priority. If it has no usable entry, MKVCraft checks local entries with the same complete volume label against two distinct protected video units. The label by itself never establishes a match. Every protected unit is still checked during reading. No keys are saved in the application or sent to a server.

Verified update receipts in UpdateState keep a ZIP packaging delay from triggering repeat downloads. Successful updates read the files back and remove temporary recovery copies. If an update fails, preserve the Recovery folder until the inventory has been checked.

### Video Optimizer via MCP

In **Connect an AI client**, enable **Video Optimizer**, select separate read and save folders and copy the configuration into your client. This preview uses the `--allow-optimizer` grant. All operations require `--input`. Saving also requires `--output`. Optical drive, network and UI permissions are unnecessary. Choose folders containing only the files this client should access. Exclude active copies.

Use `video_optimizer` with `{"operation":"inspect","source":"Movie.mkv"}` and poll `job_status` for the list of tested encoders. Use an encoder ID from that result. A sample request for an AMD GPU might look like this.

```json
{
  "operation": "sample",
  "source": "Movie.mkv",
  "folder": "scene-comparison",
  "encoder": "av1_vaapi:renderD128",
  "quality": "balanced",
  "gpu_decode": true,
  "start": "00:12:30",
  "seconds": 15
}
```

The output folder must be new. Poll `job_status` for stage progress, verified checks and relative output paths. To cancel, call `stop` with the returned `job_id`. For an automatic estimate, set `operation` to `estimate` and omit folder, start and seconds. For full conversion, use `encode` with a new folder and omit start and seconds. Quality options are `detail`, `balanced` and `smaller`. Existing files stay in place. Keep offline Personal builds private.

### Intro removal preview

For a single file, choose **Find possible intro**. MKVCraft checks opening chapter names, chapter timing and changes in compressed video frame sizes. A short logo before the suggested chapter stays in the episode. Creating a preview is optional. **Discard preview** releases the temporary copy. Review the cut times before saving. With ambiguous timing, choose a chapter or add another episode to compare.

Open **Video Optimizer → Intro removal** and choose two completed MKVCraft or compatible MakeMKV episodes from the same series. The first is the episode to edit. The second is only a reference. Select **Find shared intro**. When both episodes have similar chapter lengths, the detector checks for matching audio across the chapters and looks for keyframes close to both boundaries. You can also choose a chapter or set the range manually.

MKVCraft compares up to ten minutes of audio in Rust using the first compatible Dolby Digital or Dolby Digital Plus track (48 kHz, continuous, one frame per block). It looks for roughly 19 seconds to three minutes of repeated audio, even after different recaps. A match can also be a recap, a logo or recurring music. If there is no match, the suggested controls start at the first two keyframes for manual editing.

1. Adjust **Stop here** and **Resume here** by video keyframe. The selected interval will be removed. Savings are estimated using the average bitrate.
2. Optionally select **Create temporary preview**. Play the temporary MKV in your default player. Check speech, subtitles, music and picture at the transition. Adjusting either point clears approval.
3. Confirm the range. Select **Save intro only** to keep a standalone copy of the credits. Select **Save episode without intro** for the edited episode. Use a new filename with enough free space for a second copy. Both input files stay in place. Opening titles and credits can differ between episodes even when the theme music matches.

Matching, preview creation, cutting and verification run inside MKVCraft. The editor copies retained packets without encoding, rebuilds the seek index and adjusts simple chapters. It compares retained packet hashes and track metadata before saving. TrueHD waits for its next major sync, which can leave a short gap. Subtitles spanning the cut may display differently. Custom segment tags are omitted. Keep the source for archival use.

Editing requires a single video and millisecond timestamps. The editor copies SimpleBlocks and supported BlockGroups, including timed PGS subtitles. It unpacks fixed, Xiph and EBML audio laces with DefaultDuration. Grouped laces, laced video, codec state changes, linked segments and nested or ordered chapters are unsupported. Without compatible Dolby Digital audio, use video chapter matching or choose keyframes manually. Review each episode separately.

### Audio & subtitles

In **Season Movie**, click **Deselect tracks with gaps** on either tab to uncheck audio and subtitle tracks missing from any episode. Other choices stay unchanged. Review the checked tracks and choose **Apply selection**.

Open **Audio & subtitles** after opening an MKV in Video Optimization, checking episodes in Season Movie or selecting disc titles for MKV export. Check the languages to keep, then adjust individual tracks. **Recommended only** picks one audio track per title. It favors coverage across episodes, main audio, original-language tags, lossless formats and channel count. Default playback alone cannot identify the original language. **Forced only** keeps subtitle tracks marked forced. It cannot extract forced lines embedded in a full subtitle track.

**Apply selection** updates new estimates, samples, join previews and exports. Reopen the selector to change your choices. The source files stay unchanged. A whole-disc backup always includes every track.

### Season Movie

In Season Movie and Intro Removal, MKVCraft also compares changes in compressed frame sizes across similarly timed chapters in the first ten minutes. This Rust check runs locally without decoding pictures. It can recognize short edits even when audio differs or is missing. It needs several distinctive matching sections near both ends of a chapter. Re-encoding can change the pattern. Preview each suggested join. A missing track warning concerns only the listed soundtrack or subtitles and is separate from intro detection.

Open **Video Optimizer → Season Movie**. Add 2–64 finished MKVCraft or compatible MakeMKV episodes. Check their order and edit the chapter names. The first episode stays complete, including its opening. **Check tracks & find intros** compares later episodes to the first using video patterns, audio fingerprints and chapter timing. Choose a range yourself if needed. **No intro** keeps that episode intact.

Review the cuts by keyframe and use **Create temporary preview** to check the transition. Check the missing track warnings. Choose **Save Season Movie** and a new MKV filename with room for a full copy. Saving and verification can take a long time. Each stage reports progress and can be cancelled.

The Rust writer copies compatible video, audio and subtitle packets without re-encoding and reads them back to check their hashes and timestamps. It creates one chapter per episode, keeps the first cover and replaces the original chapter lists and custom segment tags. Missing tracks have gaps. Tracks with identical settings are matched by occurrence, so review language and commentary order. TrueHD restarts can introduce a short gap. Subtitles spanning a cut may display differently. This feature uses the same input restrictions as Intro removal. A new episode must start at a video keyframe. Incompatible track layouts stop the export. Keep the original episodes.

## UHD Dolby Vision preview

For supported dual-stream Profile 7 UHD titles, **Save titles** automatically pairs the primary HEVC video with its enhancement stream using presentation timestamps. Keep the primary video selected. The log reports detection and a separate read-back result. The preview checks each RPU checksum, both video layers, and the saved track header and video payloads. It rejects missing pairs and corrupt metadata before publishing the MKV. Ordinary HDR10 remains HDR10.

This preview targets UHD PIDs 0x1011 and 0x1015. Other layouts may be unsupported. A successful structural check on an older MKV cannot establish whether every source layer was captured. Keep your original until you verify the new file on compatible equipment. Older HDR10 files need an original Dolby Vision source to restore missing data.

Selecting a TrueHD track also saves its embedded Dolby Digital fallback when detected. The fallback stays separate and is never made the default. At the natural end of a playlist, continuous audio that started late can finish up to three seconds after the video. An intentional video cut still ends the audio.

For HEVC playlists, chapter starts can move back to a nearby random access picture by at most eight frames or 350 ms, whichever is shorter. A final mark less than half a second from the end is treated as a navigation stop when earlier chapters exist. The writer copies initial HDR mastering and light-level messages into the decoder configuration for each available HEVC layer and keeps the original in-frame metadata. Verify dynamic HDR against the actual source before replacing any backup.

### Main movie selection

The **Main** label identifies the likely feature. **Main movie only** ticks just that title. Automatic filenames and the MCP scan field `main_title_index` use the same choice. The scanner prefers video and estimates how much runtime a multi-part playlist can support from its distinct media files, so repeating a short clip need not outrank a movie. Review alternate cuts and TV episodes before saving. All titles stay available, and custom filename patterns are unchanged.

### TV episode suggestions

On recognized season discs, use **Review episode order…** to compare playlists with the disc menu. Change the season and starting episode, move rows up or down, or move a title between episodes and extras. Applying replaces title and file names for this scan and selects just the episodes. It does not change saved files. **Episodes only** changes the ticks without replacing names.

On compatible discs, matching English episode headings and play buttons in the disc menu supply the episode range. The app suggests playlist order when the primary playlists match the count. Menu software is never executed. For the previously checked Game of Thrones season 1 edition, known playlist runtimes provide a fallback. If numbering is unavailable, the desktop app can continue from the previous disc of the same series and season, including corrections you applied. This sequence is kept only in the current session. For other season labels, similar video and audio tracks, runtime and size suggest episode groups. Playlist order can differ from broadcast order. A starting number of 0 keeps the disc number in the suggested names. The MCP scan returns an episode suggestion per title and no single main title for a detected group.

Labels such as `Show S02D03`, `Show Season 2 Disc 3` and `Show Sesong 2 Disc 3` can trigger episode suggestions. For an unrecognized Blu-ray or UHD label, choose **Name TV episodes…**, review the suggested group, and enter the show name, season and first episode. Only applying the changes replaces filenames. The app cannot determine broadcast order from disc size alone.

### Disc titles and optional online lookup

Open **Disc titles & online lookup…** after a Blu-ray or UHD scan. The scanner looks for embedded disc metadata and quoted text in small Blu-ray Java menu archives. It never runs menu software. Graphics, custom scripts, large archives and some languages can leave gaps. The MCP scan includes local `menu_titles` candidates in their original discovery order. That order has no relationship to playlist numbers.

Choose **Search online** once or enable **Look up missing details automatically on each scan**. The setting is off by default. Automatic search uses an embedded title on an unlocked disc. When only a folder or volume label is available, review or edit the search text before searching manually. Only the desktop interface performs these lookups.

- Series names go to [TVmaze](https://www.tvmaze.com/) ([CC BY-SA](https://creativecommons.org/licenses/by-sa/4.0/)). Review the episode order and first number before applying names. A match marked **Menu text + TVmaze** also appears in the disc menu. A TV listing alone cannot confirm playlist order.
- Film titles go to [Wikidata](https://www.wikidata.org/). Check the year and source for remakes and alternate cuts.

The online search leaves current names intact. **Use name** replaces one proposed title and filename for this scan. It leaves existing files and track selection alone. The primary providers require no account or API key.

#### Cross-checks and offline results

The disc supplies the playlist, duration and menu evidence. TVmaze supplies broadcast order and, where exactly one DVD list exists, DVD order. These can differ. MKVCraft displays competing names and time differences side by side. A difference over two minutes triggers review. Listings may include advertising time. A high-confidence episode suggestion requires matching menu text, a matching menu number and a consistent published runtime. Always verify the actual playlist order.

For a second source, open **Optional TMDB cross-check and fallback**. Paste a [TMDB API Read Access Token](https://www.themoviedb.org/settings/api) for this session or configure the environment variable `MKVCRAFT_TMDB_TOKEN` before starting the desktop app. The app sends the title and, for shows, the season number to TMDB when configured. If one provider fails, the available results remain visible. Without a token, the app uses the primary provider and local cache. This product uses the TMDB API but is not endorsed or certified by TMDB. [TMDB logo source](https://commons.wikimedia.org/wiki/File:Tmdb.new.logo.svg).

Search responses, including title information, are stored in `title-cache` beside `settings.conf`. Search uses cached responses for seven days. **Refresh from network** checks immediately. Older cached responses remain available during outages. To clear the history, close the app and remove just that cache directory. The cache contains no access token or media. Online results never modify track selection or reorder playlists.

Some discs share menu references with other episodes. The checked Game of Thrones Season 2 Disc 4 UHD edition includes entries for episodes 5, 6 and 10. MKVCraft suggests episode 10 only when the menu, title text and primary playlist details match this edition. For other shows, a lone primary UHD playlist with lossless sound can take priority over a group of smaller bonus titles. This signal alone does not establish a season episode number. Choose **Episodes only** to leave extras out of the export.

### VLC season playlists

In **Video Optimizer → Season Movie**, choose **VLC playlist · skip repeated intros**. Add 2–64 finished MKVs from the same folder in playback order. Choose **Find repeated intros**, review the ranges and choose **No intro** for any episode that should play in full. Save the new `.m3u8` beside the episodes.

The first episode plays in full. For later episodes, VLC plays any cold open and then resumes at the end of the opening. A brief pause can occur as VLC reopens a file. The playlist uses VLC playback options. Other players may ignore them and play a split episode twice. Keep the playlist with the original filenames when moving the season. Each MKV keeps its original tracks and chapters. This saves rewriting the video and leaves the original file sizes unchanged.

## License

MKVCraft is free and open source under the [MIT License](LICENSE). Third-party parts keep their own licences: see [THIRD-PARTY.txt](THIRD-PARTY.txt), or **Help → About → Third-party notices** in the app. Firmware images, disc keys and helper programs from other makers are not covered by it and are not distributed here.
