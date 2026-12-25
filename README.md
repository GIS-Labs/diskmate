# diskmate

English | [简体中文](README.zh-CN.md)

diskmate is an open-source cleanup tool for the Windows C: drive. For every
item that takes up space it tells you what it is and whether it is safe to
remove, and it can clean up safely, move data to another drive, and undo.

> Status: early development. The project skeleton is in place; scanning,
> rules, actions and the real UI are being built.

## Requirements

- Windows 10 1809 or later
- Rust stable (installed via [rustup](https://rustup.rs/)) with the MSVC toolchain

## Build and run

```powershell
cargo build
cargo run -p diskmate
```

Run the same checks as CI:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Project layout

```
diskmate/
├─ crates/
│  ├─ scan/      scan engine
│  ├─ rules/     rule loading, path expansion, matching, detection conditions
│  ├─ actions/   delete, migrate, run commands, compact virtual disks
│  └─ journal/   operation journal and undo
├─ rules/        *.toml rule files
└─ app/          Slint UI
```

## Files diskmate writes

| What | Where |
| --- | --- |
| Config | `%LOCALAPPDATA%\diskmate\config.toml` |
| Logs (daily, last 14 kept) | `%LOCALAPPDATA%\diskmate\logs\` |

Set `DISKMATE_DATA_DIR` to use a different directory. Set `RUST_LOG` (for
example `RUST_LOG=debug`) to change the log level.

Config options:

```toml
# "auto" follows the system language; "zh" or "en" forces one.
language = "auto"
# Directories the scanner skips.
exclude_dirs = ['D:\data']
```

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
