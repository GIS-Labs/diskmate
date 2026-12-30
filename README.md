# diskmate

English | [简体中文](README.zh-CN.md)

diskmate is an open-source cleanup tool for the Windows C: drive: it tells
you what each item taking up space is and whether it can go, cleans up
safely, moves growing folders to another drive, and can undo.

<img src="docs/screenshots/en/overview-dark.jpg" alt="diskmate overview page: free space on C:, suggestions and the folders that grew most this week">

> Status: v0.3 preview
> ([v0.3.0-preview.1](https://github.com/GIS-Labs/diskmate/releases/tag/v0.3.0-preview.1)).
> Preview releases are for trying out; things may still change. The
> screenshots show sample data; diskmate is in Chinese too.

## Features

The screenshots follow your GitHub theme: dark or light.

**Overview.** Free space on C:, how much it grew last week and when it will
run low at that pace, the biggest suggestions (each one button) and the
folders that grew most since the last scan.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/overview-dark.jpg">
  <img src="docs/screenshots/en/overview-light.jpg" alt="Overview page">
</picture>

**Clean.** Scans what each rule matches on C: (caches, temporary files, chat
app files, virtual disks and so on) and groups it into "Safe to clean",
"Better moved to another drive" and "Needs your decision". Every item says
what it is, what happens if it is removed and whether it can be recovered.
Caches that programs regenerate are deleted directly; your own files go to
the Recycle Bin. After cleaning you stay on the page: what was cleaned this
time is listed at the bottom, and you can go on without scanning again.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/clean-dark.jpg">
  <img src="docs/screenshots/en/clean-light.jpg" alt="Clean page after cleaning, with the items cleaned this time">
</picture>

**Growth.** Every scan that reads the whole drive keeps a snapshot of folder
sizes. The Growth page compares two snapshots and lists the folders that
grew, so you see what keeps filling up C:.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/growth-dark.jpg">
  <img src="docs/screenshots/en/growth-light.jpg" alt="Growth page">
</picture>

**Migrate.** A wizard moves folders that keep growing (Downloads, Videos,
Documents, …) to another drive the way Explorer's "Location → Move" does,
and gives the steps for WeChat, QQ and WeCom files. It shows the preview
first, copies and checks the files, and puts everything back if it is
cancelled or fails. Migrations can be undone.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/migrate-dark.jpg">
  <img src="docs/screenshots/en/migrate-light.jpg" alt="Migrate wizard, preview step">
</picture>

**Software.** Installed programs sorted by the space they take, with their
uninstallers one click away, and folders in AppData and ProgramData left
over by programs that are gone. Leftovers are only a guess, so none is
ticked; ticked ones go to the Recycle Bin.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/software-dark.jpg">
  <img src="docs/screenshots/en/software-light.jpg" alt="Software page">
</picture>

**Space map.** A treemap of the whole drive: every folder is a block sized by
the space it takes and coloured by the kind of files in it (video, images,
installers, programs, caches, ...); what a cleaning rule covers is outlined.
Two levels are shown by default (a slider goes up to five); click a block for
its details and its ten biggest items, double-click or click a striped block
to go in. It is opened from the Disks page.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/en/space-map-dark.jpg">
  <img src="docs/screenshots/en/space-map-light.jpg" alt="Space map of drive C:">
</picture>

Also:

- **Disks**: the other local drives, their biggest files and folders, and
  growth snapshots per drive.
- **Tray and low-space alert**: a notification area icon that checks the
  free space on C: every 10 minutes and notifies you when it gets low;
  optionally starts with Windows.
- **History and undo**: every action is recorded. Recycle Bin deletions and
  migrations can be undone on the History page.
- **Administrator rights only when needed**: diskmate runs as a normal user
  and starts a small helper as administrator only for the items that need
  it (see [Administrator rights](#administrator-rights)).

## Download and install

Download from [Releases](https://github.com/GIS-Labs/diskmate/releases).
Each release has an installer and a portable zip; next to each file is a
`.sha256` file with its SHA256 checksum.

**Installer** (`diskmate-v<version>-setup.exe`)

1. Run the installer. It installs for all users into
   `C:\Program Files\diskmate` and needs administrator rights (one UAC
   prompt). Program Files is used because diskmate's helper runs as
   administrator: only administrators can change the programs there. The
   installer adds diskmate to the Start menu and, if you tick the box, to
   the desktop.
2. To uninstall, use Settings > Apps > Installed apps ("Apps and
   features"); this also asks for administrator rights. The uninstaller asks
   whether to delete `%LOCALAPPDATA%\diskmate` (config, logs, journal and
   growth snapshots) as well.

**Portable zip** (`diskmate-v<version>-windows-x64.zip`)

1. Unzip it anywhere and double-click `diskmate.exe`. Nothing is installed;
   the rules are built into the program. Keep `diskmate-helper.exe` next to
   `diskmate.exe`: diskmate starts it for items that need administrator
   rights. Because the helper runs as administrator, keep the portable copy
   in a folder you trust that other programs cannot change; diskmate notes
   in its log when its folder can be changed without administrator rights.
2. To remove it, turn off "Start with Windows" in Settings if you turned it
   on, then delete the folder, and `%LOCALAPPDATA%\diskmate` if you want its
   config, logs, journal and snapshots gone too.

**SmartScreen.** Neither the installer nor the program is code-signed yet.
On first run Windows SmartScreen may say "Windows protected your PC": click
**More info**, then **Run anyway**.

## Requirements

To build from source you need:

- Windows 10 1809 or later
- Rust stable, installed via [rustup](https://rustup.rs/) with the MSVC
  toolchain (the default on Windows)
- Visual Studio Build Tools with the "Desktop development with C++" workload
  (the MSVC linker and the Windows SDK)

## Build and run

```powershell
git clone https://github.com/GIS-Labs/diskmate.git
cd diskmate
cargo run -p diskmate --release
```

The first build downloads and compiles all dependencies and takes several
minutes. The program ends up in `target\release\diskmate.exe`.
`cargo build --release --workspace` also builds the elevated helper,
`target\release\diskmate-helper.exe`, next to it.

Run the same checks as CI:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Administrator rights

diskmate starts as a normal user. Scanning and most actions work that way.
These items need administrator rights:

- Windows temporary files (`C:\Windows\Temp`)
- Windows Update download cache
- Old Windows installation (`Windows.old`)
- Crash dumps and Windows error reports stored under `C:\Windows` or
  `C:\ProgramData` (those in your user folder do not)
- Delivery Optimization cache
- Hibernation file (`powercfg /hibernate off`)
- Component store cleanup (WinSxS, via DISM)
- Compacting the WSL and Docker Desktop virtual disks (uses `diskpart`)

When you run one of these while diskmate runs as a normal user, diskmate
starts its helper `diskmate-helper.exe` (next to `diskmate.exe`) with
administrator rights. Windows asks for UAC confirmation once; later items
reuse the helper without asking, until it exits by itself after five idle
minutes. diskmate itself keeps running as a normal user.

The helper only runs the actions of these rules, only on the paths the rule
matches on your machine, and never touches forbidden paths. It accepts
requests only from `diskmate.exe` in its own folder, writes no files of its
own, and everything it does goes into diskmate's journal as usual. The
security design is described in `crates/helper/src/lib.rs`.

If you decline the prompt or the helper is missing, nothing runs and the
result offers "Restart as administrator", which opens a new elevated
diskmate. You can also start it with "Run as administrator" from the start.

## Safety

- **Only regenerated caches are deleted directly.** Caches and temporary
  files that programs recreate by themselves (browser and package caches,
  temp folders, thumbnails, crash dumps, Windows Update downloads, …) are
  deleted for good, so the space is freed at once. Everything else, your own
  files above all, goes to the Recycle Bin. Each rule says which
  (`delete = "permanent"` in its file), and so do its explanation and the
  confirmation dialog. Paths too long for the Recycle Bin are skipped and
  reported. Windows may not keep very large items such as `Windows.old` in
  the Recycle Bin; that item's explanation warns about it.
- **Recycle Bin deletions and migrations can be undone** on the History
  page: recycled files are put back, migrated folders are moved back and the
  link removed. Direct deletions, commands (DISM, `powercfg`, …) and disk
  compaction cannot be undone; each item's explanation says whether and how
  its effect can be reversed.
- **Forbidden paths are never touched.** Rules in `rules/forbidden/` protect
  places such as `C:\Windows\System32`, `C:\Windows\Installer`,
  `C:\Program Files`, the page file and `System Volume Information`. Any action that would reach them is refused,
  including undo. Drive roots, relative paths and paths with `..` are refused
  too.
- Files that are in use are skipped and reported, not forced.

## Rules

What diskmate knows about each item comes from rule files in `rules/`, one
TOML file per rule, grouped by folder (`system`, `browser`, `chat`,
`personal`, `dev`, `forbidden`). The rules are built into the program, so
after changing or adding a rule, build again with `cargo run`.

The file format is documented in [docs/rules.md](docs/rules.md). Rule
contributions are welcome: a new rule for a program that fills up drive C:
is usually a single TOML file. Please run it on a real machine first and make
the explanation say what the item is, what happens if it is removed, and
whether it can be recovered.

## Project layout

```
diskmate/
├─ crates/
│  ├─ scan/      scan engine
│  ├─ rules/     rule loading, path expansion, matching, detection conditions
│  ├─ actions/   delete, migrate, run commands, compact virtual disks
│  ├─ journal/   operation journal and undo
│  ├─ growth/    growth tracking: drive snapshots and comparing them
│  ├─ drives/    other local drives: listing them, whole-drive scan, biggest files
│  └─ helper/    diskmate-helper.exe: runs administrator actions on request
├─ rules/        *.toml rule files (built into the program)
├─ docs/         rules.md: rule file format; signing.md: code signing plan;
│               screenshots/: README screenshots (en/: English);
│               design/: UI designs
├─ installer/    Inno Setup script for the installer
└─ app/          Slint UI and the diskmate program
```

## Files diskmate writes

| What | Where |
| --- | --- |
| Config | `%LOCALAPPDATA%\diskmate\config.toml` |
| Logs (daily, last 14 kept) | `%LOCALAPPDATA%\diskmate\logs\` |
| Operation journal (for history and undo) | `%LOCALAPPDATA%\diskmate\journal\` |
| Growth snapshots (folder sizes after each scan that read the whole drive) | `%LOCALAPPDATA%\diskmate\snapshots\` |

Set `DISKMATE_DATA_DIR` to use a different directory. Set `RUST_LOG` (for
example `RUST_LOG=debug`) to change the log level.

Config options (most can also be changed on the Settings page):

```toml
# "auto" follows the system language; "zh" or "en" forces one.
language = "auto"
# "system" follows the Windows light/dark setting; "dark" or "light" forces one.
# Also set from the appearance button in the title bar.
theme = "system"
# Directories the scanner skips.
exclude_dirs = ['D:\data']
# Show the notification area (tray) icon while diskmate runs.
tray = true
# Closing the window hides it to the tray instead of quitting.
close_to_tray = false
# Notify when drive C: has less than this many GB free; 0 turns it off.
# Needs the tray icon. Free space is checked every 10 minutes.
low_space_gb = 20
# Growth snapshots kept per drive; older ones are deleted.
snapshot_keep = 10
# Rules hidden with "Ignore, don't show again" on the Clean page;
# restore them in Settings > Excluded and ignored.
ignored_rules = []
```

Starting with Windows is off by default. When it is on, the
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `diskmate`
starts `diskmate.exe --tray`, which shows only the tray icon. Starting
diskmate again while it runs brings the running copy forward.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

The UI is built with [Slint](https://slint.dev), used under the Slint
Royalty-free Desktop, Mobile, and Web Applications License.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
