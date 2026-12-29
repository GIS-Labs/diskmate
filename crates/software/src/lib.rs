//! Installed software: what each program takes up, starting its
//! uninstaller, and folders left behind by programs that are gone.
//!
//! - [`installed_apps`] reads the registry's `Uninstall` keys (machine
//!   64-bit and 32-bit views, current user), the list "Programs and
//!   Features" shows. [`parse_entry`] does the interpreting and is tested
//!   on hand-built [`RawEntry`]s.
//! - [`rank`] sizes each program by its install folder, reusing the scan
//!   results through [`ScanSizes`], and falls back to the installer's
//!   estimate ([`SizeSource::Estimated`]) when the folder is unknown or
//!   shared.
//! - [`launch_uninstaller`] starts the program's own uninstaller
//!   ([`UninstallWatch`] tells when it is over) and
//!   [`open_installed_apps_settings`] opens Settings > Apps. Nothing is
//!   uninstalled silently; the user always confirms in the window that
//!   opens.
//! - [`find_leftovers`] lists folders in `%APPDATA%`, `%LOCALAPPDATA%` and
//!   `%PROGRAMDATA%` that look like leftovers of uninstalled programs. It
//!   is deliberately conservative (see [`leftovers`]); every leftover has
//!   risk `confirm`, and [`recycle_leftovers`] only moves folders to the
//!   recycle bin.

pub mod leftovers;
mod paths;
mod ranking;
mod registry;
mod uninstall;

pub use leftovers::{
    default_roots, find_leftovers, is_ignored_name, program_folders, recycle_leftovers,
    InstalledIndex, Leftover, LeftoverOptions, LeftoverRoot, RecycleError, RootKind,
    IGNORED_FOLDERS,
};
pub use paths::SharedDirs;
pub use ranking::{rank, DirSizes, RankedApp, ScanSizes, SizeSource};
pub use registry::{
    installed_apps, parse_entries, parse_entry, read_entries, InstalledApp, RawEntry, RegValue,
    Source, VALUE_NAMES,
};
pub use uninstall::{
    launch_uninstaller, open_installed_apps_settings, split_command, uninstall_launch, Launch,
    UninstallError, UninstallState, UninstallWatch, Uninstaller, EXIT_GRACE, HANDOVER_EXIT,
    WATCH_TIMEOUT,
};
