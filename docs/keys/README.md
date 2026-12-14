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
