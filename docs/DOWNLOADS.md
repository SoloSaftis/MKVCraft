# Download and setup guide

**For educational purposes only.** Use only media, software and data you are authorized to use. This project does not grant rights to third-party files.

## Choose one application package

Start with the [official project releases](https://github.com/SoloSaftis/MKVCraft/releases/latest). Under **Assets**, select one package and the matching **SHA256SUMS.txt**. The automatic source archives are for developers. Standalone icon files are optional.

| Computer | Package | How to start |
| --- | --- | --- |
| Windows x64, one account | CurrentUser MSI | Run the installer and launch MKVCraft from Start. |
| Windows x64, shared PC | AllUsers MSI | Install with administrator approval. Run as a regular user. |
| Windows x64, portable | Portable ZIP | Extract into a new folder and open MKVCraft.exe. Preferences use your profile. |
| Debian or Ubuntu x86-64 | amd64.deb | Use apt with the local package. |
| Fedora or compatible x86-64 | x86_64.rpm | Use dnf with the local package. |
| Arch or CachyOS x86-64 | .pkg.tar.zst | Use pacman with the local package. |

See the [distribution commands](../README.md#linux-installation) or [two-folder Linux setup](LINUX.md). Linux requires glibc 2.35 or later, working graphics (Vulkan recommended), X11 or Wayland libraries, a desktop portal and normal user access to the optical drive. Get libraries from the distribution and graphics drivers from a trusted OS or hardware vendor.

### Verify your download

The packages are unsigned. Check the GitHub owner and release tag first. Compare the exact file's SHA-256 with its entry in the release manifest. A match verifies the bytes against the manifest. It cannot authenticate a compromised account. Stop if the file is missing or different.

**Windows PowerShell** in your download directory, substituting the downloaded filename

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\MKVCraft-0.3.0-Windows-x64-CurrentUser.msi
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
| Read a Windows LibreDrive report | [MakeMKV](https://www.makemkv.com/download/) | Install the Windows edition from the publisher. MKVCraft checks the installed sdftool64.exe in the standard location against a pinned hash. An absent or different version leaves the report unavailable. |
| Check drive support | [MakeMKV SDF guidance](https://forum.makemkv.com/forum/viewtopic.php?f=19&t=39869) and [supported revisions](https://forum.makemkv.com/forum/viewtopic.php?p=79712#p79712) | Let MakeMKV update its drive data. A working drive needs no firmware change. LibreDrive alone does not establish UHD capability. |
| Select authorized disc data | Your own authorized keydb.cfg file or folder | Set the path in **Disc keys**. The optional update check compares the published FindVUK date. It does not install a database. No keys are supplied. Without suitable data use unprotected material. |
| Run local chat | [Ollama on Windows](https://ollama.com/download/windows), [Ollama on Linux](https://ollama.com/download/linux) or [LM Studio](https://lmstudio.ai/download) | Choose one server. Obtain a compatible chat model through its model manager under the model license. Load it, start the service, select **Settings → AI**, pick the preset and choose **Load models**. |
| Use hosted chat | Your own provider with a compatible chat API | No plugin is needed. Use its HTTPS base address, model ID and your own key. Keep secrets out of URLs. Review [costs and privacy](../README.md#ai-chat). |
| Connect an external AI client | A trusted [MCP client](https://modelcontextprotocol.io/docs/learn/architecture) supporting local stdio | The server ships inside MKVCraft. Use **Help → Connect an AI client** and the [permission guide](../README.md#connect-an-ai-client). Remove the client entry to disconnect. |
| Check a firmware library | [Publisher archive documentation](https://github.com/freemkv/marketing/blob/main/scripts/firmware-release.md) | Only if needed, the app can retrieve about 1.5 GB. The offline MCP importer accepts the original .tar.gz. Only reviewed packages matching the pinned sizes and checksums are retained. |
| Optional Windows compatibility check | [freemkv Firmware Utility v0.18.4](https://github.com/freemkv/freemkv-firmware/releases/tag/v0.18.4) | Only if the desktop asks for it, select the original Windows x64 ZIP. Let MKVCraft verify it. Linux has no firmware write workflow. |

## Stop conditions and recovery

- **Firmware** — if the drive works, LibreDrive is enabled, or support is uncertain, keep the current firmware. Run **Firmware → Run offline safety tests** for simulated checks. No real write is needed. Read the [firmware policy](../README.md#firmware) and [versioned helper checks](https://github.com/SoloSaftis/MKVCraft/blob/v0.3.0/src/firmware.rs). A matching filename or a newer version is insufficient. Never replace a pin to accept an unverified tool.
- **Drive missing** — check the enclosure, power and OS drive list. On Linux check mounting and user permissions. Avoid running the desktop as root.
- **Empty model list** — check the service and loaded model. Some providers require a manually entered model ID. Keep keys and identifying details out of chat.
- **Interrupted export** — check free space and permissions. Keep partial output for inspection and retry in a fresh folder.
- **Upgrade or rollback** — retain a verified prior package and back up preferences. Uninstall through Windows Installed Apps or your distribution's package manager. For portable use keep versions in separate folders. Rolling back the app does not roll back drive firmware.

For developer tools, tests and release procedures see [Maintainer handover](MAINTENANCE.md).
