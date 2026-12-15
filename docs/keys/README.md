# Disc keys and KEYDB.cfg setup in MKVCraft

[MKVCraft](../../README.md) · [Downloads](../DOWNLOADS.md) · [Troubleshooting](#troubleshooting)

For educational purposes only. Use only discs and data you are authorized to use.

MKVCraft can read a local `KEYDB.cfg` file for AACS-protected Blu-ray and UHD Blu-ray discs. The app and its installers contain no disc keys. You can open unprotected media without a database.

## 1. Locate your database

If your database is in a ZIP archive, extract it first. Keep the configuration file in a private folder that your desktop account can read. You can use its current location on Windows or Linux.

| System | Example location |
| --- | --- |
| Windows | `Documents\MKVCraft\KEYDB.cfg` in your user profile |
| Linux | `Documents/MKVCraft/KEYDB.cfg` in your home directory |

These are examples. MKVCraft uses the path you select. If you already have an authorized database in another application's folder, you can select the file there.

## 2. Select the file

1. Open **Disc keys** on the menu bar or **Settings → Disc keys**.
2. Click **Choose…** and select the extracted `.cfg` file.
3. Look for **Database found**. This confirms the path exists. A disc still needs a matching entry.
4. Click **OK** to save and close settings, or **Apply** to keep settings open. Changing the path reopens the current disc.

You can also enter a folder path. MKVCraft looks for `keydb.cfg`, `KEYDB.cfg`, `keydb_eng.cfg` and `keydb_eng/keydb.cfg`, in that order. On Linux the spelling and capitalization matter. If the folder contains several versions, choose the file directly.

## 3. Check or change the database

**Check for updates** contacts FindVUK and compares the published date with the date in your local file when available. This check sends no disc identifier and leaves your files unchanged.

To switch databases, keep the old file until you have checked the new one. Select the new path and click **Apply**. In the local preview, Apply retries a locked disc even when the path is unchanged. To remove the saved path, click **Clear** and **OK**. The file stays on your computer.

### Manage languages in 0.4.5

**Settings → Disc keys → Check all languages** checks the archive dates for all 16 supported languages without downloading database contents. Archive timestamps can differ from the creation time inside the file. The installer compares the internal dates before replacing a database.

Choose **Download and manage languages…**. Installed editions are included automatically. Tick any additional languages and select the active one. Review the provider and destination before confirming. Cancel leaves the collection unchanged. FindVUK receives HTTPS requests with your IP address and the requested languages. MKVCraft sends no disc identifiers or local keys. Only download data you are authorized to use.

Each archive can use about 24 MB of bandwidth. The app saves languages individually, reports failures and keeps successful updates. Return to the same dialog to add more languages. To switch between installed databases offline, select a language from the installed list and click **Apply**. Reopen a loaded disc after updating the same file.

Standalone downloads go in `Downloads/<language>` beside the settings file. A custom file outside this folder stays unchanged. Indexed collections also maintain the original ZIPs and both manifests. The preview stores a verified timestamp and checksum for each edition in UpdateState. This keeps the ZIP packaging delay from triggering a repeated download.

Version 0.4.8 keeps a `Before-update-…` folder per update. The local preview stages the previous files in `Recovery/<language code>-…`, reads the replacements back, and removes the temporary copies after verification. If interrupted during replacement, close the app, preserve the current files and restore the matching set from one backup. For a collection, restore the CFG to its language folder, the ZIP to Originals and both manifests to the root. Verify the inventory before retrying. The archive has no independent publisher signature check. Downloads require confirmation each time.

## Troubleshooting

| What you see | What to check |
| --- | --- |
| **Database missing** | Check that the file is extracted, readable and still at the selected location. Check for a hidden `.txt` extension. |
| **Local creation date unavailable** | The date checker could not read a recognized timestamp. This message alone does not tell you whether the disc has a matching entry. |
| **Database found**, but a disc still fails | Check the exact disc edition, media condition and drive support. The presence of a file cannot establish a match. |
| A Windows path after moving to Linux | Select the corresponding local file again on Linux. |

Keep database files, keys, personal paths and disc identifiers out of GitHub issues and screenshots. AI provider API keys belong in **Settings → AI**.

## External references

- [FindVUK Online Database](https://fvonline-db.bplaced.net/)
- [Manual KEYDB.cfg installation for MakeMKV](https://github.com/blackgis/MakeMKV-manual-keydb.cfg-download-and-install/blob/main/README.md) by blackgis. This guide covers a different application.
