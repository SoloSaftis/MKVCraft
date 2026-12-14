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

To switch databases, keep the old file until you have checked the new one. Select the new path and click **Apply**. If you replaced a file at the same path, close and reopen the disc. To remove the saved path, click **Clear** and **OK**. The file stays on your computer.

### Download and install in 0.4.4

Open **Settings → Disc keys**. **Check for updates** compares dates only. The website date covers multiple languages, so an individual edition can still be current.

Choose a language and click **Download and install…**. Review the third-party provider and destination. Confirm only if you are authorized to use the data. Cancel leaves your files unchanged. FindVUK receives a normal HTTPS request with your IP address and language. MKVCraft sends no disc identifiers or local keys. No database ships with the app.

After confirmation, MKVCraft checks the ZIP, creation time and record count, then selects the installed file immediately. Reopen any loaded disc. Standalone downloads go in `Downloads/<language>` beside the MKVCraft settings file. An unrelated file you selected stays where it was. For an indexed collection, selecting its database fixes the language and updates its matching ZIP, JSON index and checksums together.

Before replacing files, MKVCraft saves the previous set in a `Before-update-…` directory under the collection root or standalone language folder. If interrupted during replacement, close the app, preserve the current files and restore the matching set from one backup. For a collection, restore the CFG to its language folder, the ZIP to Originals and both manifests to the root. Verify the inventory before retrying. The archive has no independent publisher signature check. Downloads require confirmation each time.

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
