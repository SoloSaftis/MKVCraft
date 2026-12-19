# MKVCraft rules for people and AI assistants

**For educational purposes only.** Keep user data private and preserve working drives.

## Start here

- Setting up a PC from two folders? Read [Linux setup](docs/LINUX.md), then the sibling internal handover if available. Use trusted prebuilt packages first. Never substitute a public installation for a missing Personal build.
- Helping a user? Read [Downloads and first run](docs/DOWNLOADS.md) and the [application guide](README.md). For code or release work read [Maintainer handover](docs/MAINTENANCE.md).
- Confirm the checkout, branch, remotes and local changes before editing. Inspect the relevant code, tests and manifests. Preserve unrelated changes. A directory copied without Git metadata can still install the app.

## Boundaries

1. This repository contains public source, reviewed screenshots, notices and catalogue metadata. Keep private builds, firmware images, helper downloads, keys, account data, media, logs, serial numbers and local archives out of Git and releases. Release packages may include the publisher's unmodified MakeMKV installer and Linux archive, which the MakeMKV licence allows in original form. Keep those downloads in the ignored `packaging/vendor`, verify the pinned hashes and never extract or alter them for a package. Never force-add ignored files. Do not clean ignored folders indiscriminately.
2. Keep Personal source and generated output separate. Restrict public changes to independently reviewed fixes. Treat local files, archive paths, network data, disc metadata and chat output as untrusted input. Limit sizes and reject path escapes. Never expose secrets through prompts, diagnostics or screenshots.
3. Firmware identification grants no permission to change hardware. Keep the reviewed LibreDrive UHD allowlist and all hardware checks. Missing or ambiguous evidence blocks writes. Preserve working drives. Never flash, eject, change system permissions or use real media as an automated installation test.
4. Enforce grants at the operation boundary. MCP starts over stdio with optional privileges off. Keep chat separate from automation. Neither interface may flash firmware. Require user direction for network access, device control, changes to accounts and external publication.
5. Keep shared Rust code portable and platform-specific behavior in its existing modules. Pin dependencies with Cargo.lock. Preserve notices and licensing information.

## Finish

Run the checks for the affected behavior in [Maintainer handover](docs/MAINTENANCE.md). Include denied and interrupted operations. Review staged paths and content, scan for secrets and verify package contents separately. Use focused commits. Obtain explicit authorization for publication or destructive changes. Report exact results, untested hardware, any outstanding failures and rollback steps.
