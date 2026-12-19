# Download and setup guide

**For educational purposes only.** Use only media, software and data you are authorized to use. This project does not grant rights to third-party files.

## Choose one application package

Open [v0.4.18 for Linux, Windows and Apple Silicon](https://github.com/SoloSaftis/MKVCraft/releases/tag/v0.4.18). Under **Assets**, select one package and the matching **SHA256SUMS.txt**. The automatic source archives are for developers. Standalone icon files are optional.

| Computer | Package | How to start |
| --- | --- | --- |
| macOS 14+ on Apple Silicon | Preview ZIP | Extract the ad hoc signed app. Physical drive testing is pending. |
| Windows x64, portable | Portable ZIP | Extract into a new folder and open MKVCraft.exe. Preferences use your profile. For LibreDrive status, also run the included Setup_MakeMKV_v2.1.0.exe. |
| Debian or Ubuntu x86-64 | amd64.deb | Use apt with the local package. |
| Fedora or compatible x86-64 | x86_64.rpm | Use dnf with the local package. |
| Arch or CachyOS x86-64 | .pkg.tar.zst | Use pacman with the local package. |

See the [distribution commands](../README.md#linux-installation) or [two-folder Linux setup](LINUX.md). Linux requires glibc 2.35 or later, working graphics (Vulkan recommended), X11 or Wayland libraries, a desktop portal and normal user access to the optical drive. Get libraries from the distribution and graphics drivers from a trusted OS or hardware vendor.

### Verify your download

The packages are unsigned. Check the GitHub owner and release tag first. Compare the exact file's SHA-256 with its entry in the release manifest. A match verifies the bytes against the manifest. It cannot authenticate a compromised account. Stop if the file is missing or different.

**Windows PowerShell** in your download directory, substituting the downloaded filename

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\MKVCraft-Public-0.4.18-Windows-x64-Portable.zip
Get-Content -LiteralPath .\SHA256SUMS.txt
```

**Linux** in the download directory

```sh
sha256sum --ignore-missing --check SHA256SUMS.txt
```

Confirm that the package you chose prints **OK**. Respect any OS installation warning.

### First run

An unprotected video file requires no drive update, AI account, key database or development tools. Open a short .ts or .m2ts clip you control. If skipped, lower the minimum duration under **Settings → Video** and reopen it. Choose a fresh output directory, select a title and save. Check playback, duration, audio and subtitles before putting the source away.

## Optional components

| Task | Source | How to use it |
| --- | --- | --- |
| Read a Linux LibreDrive report in 0.4.3 or later | [Native MakeMKV on Linux](https://forum.makemkv.com/forum/viewtopic.php?f=3&t=224) | Install the original x86-64 2.1.0 executable and libraries separately. Follow the [live verification steps](LINUX.md#live-libredrive-verification). From 0.4.18 the packages include the publisher's unmodified 2.0.0 archive for the compatibility helper. |
| Read a Windows LibreDrive report | [MakeMKV](https://www.makemkv.com/download/) | Install MakeMKV 2.1.0. From 0.4.18 the portable ZIP includes the publisher's unmodified Setup_MakeMKV_v2.1.0.exe (SHA-256 `909a02f46f5189d548573b13b12131e2343d02ceeba06f456b2dbf09abafe3dc`). MKVCraft checks the installed sdftool.exe in the standard location against a pinned hash. MakeMKV 2.0.0 renamed that tool, so earlier MKVCraft versions cannot find it. The older sdftool64.exe pin still works. An absent or different version leaves the report unavailable. Not yet tested with a physical drive on Windows. |
| Check drive support | [MakeMKV SDF guidance](https://forum.makemkv.com/forum/viewtopic.php?f=19&t=39869) and [supported revisions](https://forum.makemkv.com/forum/viewtopic.php?p=79712#p79712) | Let MakeMKV update its drive data. A working drive needs no firmware change. LibreDrive alone does not establish UHD capability. |
| [Disc keys](keys/README.md) | Your own authorized [KEYDB.cfg file or folder](keys/README.md#2-select-the-file) | Set the path in **Disc keys**. The optional update check compares the published FindVUK date. No keys are supplied. See [database troubleshooting](keys/README.md#troubleshooting). |
| Run local chat | [Ollama on Windows](https://ollama.com/download/windows), [Ollama on Linux](https://ollama.com/download/linux) or [LM Studio](https://lmstudio.ai/download) | Choose one server. Obtain a compatible chat model through its model manager under the model license. Load it, start the service, select **Settings → AI**, pick the preset and choose **Load models**. |
| Use hosted chat | Your own provider with a compatible chat API | No plugin is needed. Use its HTTPS base address, model ID and your own key. Keep secrets out of URLs. Review [costs and privacy](../README.md#ai-chat). |
| Connect an external AI client | A trusted [MCP client](https://modelcontextprotocol.io/docs/learn/architecture) supporting local stdio | The server ships inside MKVCraft. Use **Help → Connect an AI client** and the [permission guide](../README.md#connect-an-ai-client). Remove the client entry to disconnect. |
| Check a firmware library | [Publisher archive documentation](https://github.com/freemkv/marketing/blob/main/scripts/firmware-release.md) | Only if needed, the app can retrieve about 1.5 GB. The offline MCP importer accepts the original .tar.gz. Only reviewed packages matching the pinned sizes and checksums are retained. |
| Native firmware checks | [DriveCraft](DRIVECRAFT.md) | Built into the application. No separate flasher download. Production writes are locked. |

## Stop conditions and recovery

- **Firmware** — if the drive works, LibreDrive is enabled, or support is uncertain, keep the current firmware. Run **Firmware → Maintenance → Run offline safety tests** for simulated checks. No real write is needed. Read the [firmware policy](../README.md#firmware) and [versioned helper checks](https://github.com/SoloSaftis/MKVCraft/blob/v0.4.3/src/firmware.rs). A matching filename or a newer version is insufficient. Never replace a pin to accept an unverified tool.
- **Drive missing** — check the enclosure, power and OS drive list. On Linux check mounting and user permissions. Avoid running the desktop as root.
- **Empty model list** — check the service and loaded model. Some providers require a manually entered model ID. Keep keys and identifying details out of chat.
- **Interrupted export** — check free space and permissions. Keep partial output for inspection and retry in a fresh folder.
- **Upgrade or rollback** — retain a verified prior package and back up preferences. Uninstall through Windows Installed Apps or your distribution's package manager. For portable use keep versions in separate folders. Rolling back the app does not roll back drive firmware.

For developer tools, tests and release procedures see [Maintainer handover](MAINTENANCE.md).
