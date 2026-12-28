//! Folders that uninstalled programs left behind in `%APPDATA%`,
//! `%LOCALAPPDATA%` and `%PROGRAMDATA%`.
//!
//! There is no record of what a program created there, so this is a
//! guess, and it errs on the side of not listing a folder:
//!
//! - only folders directly inside the three roots are looked at;
//! - folders that Windows and common tools share (`Microsoft`, `Packages`,
//!   `Temp`, `npm`, hardware vendors, ...) are never listed
//!   ([`IGNORED_FOLDERS`]), nor hidden system folders, links, folders
//!   whose names start with `.` or `{`, or names shorter than three
//!   letters;
//! - a folder is kept off the list when its name matches anything about
//!   an installed program: its name, publisher, a word of either, a folder
//!   of its install location, uninstaller or icon, or a folder in
//!   `Program Files` (programs that run without being registered);
//! - folders that changed recently (the folder itself or anything directly
//!   inside it, within the last 7 days by default) are not listed: a
//!   program still writes there, so it has not been uninstalled;
//! - folders below a minimum size are not listed.
//!
//! Every leftover has risk [`Risk::Confirm`]: the user looks at it before
//! anything happens, and [`recycle_leftovers`] only moves it to the
//! recycle bin.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use diskmate_actions::{ActionError, DeleteMode, DeletePlan, DeleteReport, Guard};
use diskmate_rules::Risk;

use crate::paths::{names_match_folder, path_key, squash, words};
use crate::ranking::DirSizes;
use crate::InstalledApp;

/// Top-level folder names that are never leftovers, compared ignoring
/// case: shared by Windows, by many programs, or by drivers and tools that
/// often do not register an uninstaller under a matching name.
pub const IGNORED_FOLDERS: &[&str] = &[
    // Windows and Microsoft.
    "Microsoft",
    "Microsoft Help",
    "MicrosoftEdge",
    "Microsoft_Corporation",
    "Packages",
    "Package Cache",
    "Temp",
    "Tmp",
    "Windows",
    "WindowsApps",
    "Comms",
    "ConnectedDevicesPlatform",
    "CrashDumps",
    "D3DSCache",
    "History",
    "IconCache",
    "Programs",
    "Publishers",
    "VirtualStore",
    "PlaceholderTileLogoFolder",
    "PeerDistRepub",
    "Application Data",
    "Desktop",
    "Documents",
    "Start Menu",
    "Templates",
    "Favorites",
    "assembly",
    "SoftwareDistribution",
    "USOPrivate",
    "USOShared",
    "ssh",
    "regid.1991-06.com.microsoft",
    "WindowsHolographicDevices",
    "Windows App Certification Kit",
    "Windows Defender",
    "Windows Defender Advanced Threat Protection",
    "Windows NT",
    "Windows Mail",
    "Windows Media Player",
    "Windows Photo Viewer",
    "Windows Portable Devices",
    "Windows Sidebar",
    "WindowsPowerShell",
    "PowerShell",
    "Microsoft OneDrive",
    "OneDrive",
    "Sun",
    "Oracle",
    "Adobe",
    "Apple",
    "Apple Computer",
    // Package managers and developer tools that keep data in AppData
    // without (always) an uninstall entry of the same name.
    "npm",
    "npm-cache",
    "pnpm",
    "pnpm-cache",
    "Yarn",
    "pip",
    "pypa",
    "Python",
    "NuGet",
    "nvm",
    "Code",
    "GitHub CLI",
    "gh",
    "Git",
    "go-build",
    "Docker",
    "Docker Desktop",
    "JetBrains",
    "chocolatey",
    "ChocolateyHttpCache",
    "scoop",
    "uv",
    "node-gyp",
    "electron",
    "electron-builder",
    "ms-playwright",
    "Cache",
    "Caches",
    "cache",
    "Logs",
    "Log",
    "CrashReports",
    "Crashpad",
    "Updates",
    "Downloaded Installations",
    // Hardware vendors: drivers often register under other names.
    "Intel",
    "NVIDIA",
    "NVIDIA Corporation",
    "AMD",
    "ATI",
    "Realtek",
    "Dell",
    "HP",
    "Hewlett-Packard",
    "Lenovo",
    "ASUS",
    "Acer",
    "MSI",
    "Synaptics",
    "Elan",
    "Logitech",
    "Razer",
    "Qualcomm",
    "Broadcom",
    "Killer Networking",
    // diskmate itself.
    "diskmate",
];

/// A folder the leftovers are looked for in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftoverRoot {
    pub kind: RootKind,
    pub path: PathBuf,
}

/// Which of the three folders a leftover is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootKind {
    /// `%APPDATA%` (`AppData\Roaming`).
    RoamingAppData,
    /// `%LOCALAPPDATA%` (`AppData\Local`).
    LocalAppData,
    /// `%PROGRAMDATA%`.
    ProgramData,
}

/// The three roots of this machine, from environment variables (those
/// that are set).
pub fn default_roots() -> Vec<LeftoverRoot> {
    [
        ("APPDATA", RootKind::RoamingAppData),
        ("LOCALAPPDATA", RootKind::LocalAppData),
        ("ProgramData", RootKind::ProgramData),
    ]
    .into_iter()
    .filter_map(|(var, kind)| {
        std::env::var_os(var).map(|path| LeftoverRoot {
            kind,
            path: PathBuf::from(path),
        })
    })
    .collect()
}

/// Folders whose names count as "installed" even without an uninstall
/// entry: the folders in `Program Files`, `Program Files (x86)` and
/// `%LOCALAPPDATA%\Programs`.
pub fn program_folders() -> Vec<String> {
    let mut dirs: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(|var| std::env::var_os(var).map(PathBuf::from))
        .collect();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(Path::new(&local).join("Programs"));
    }
    dirs.iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

/// What is known about installed programs, for matching folder names.
#[derive(Debug, Clone, Default)]
pub struct InstalledIndex {
    /// Squashed names that a folder may equal: names, publishers, their
    /// words, folder names from paths.
    exact: HashSet<String>,
    /// Squashed full names and publishers, for containment checks.
    names: Vec<String>,
}

impl InstalledIndex {
    /// Indexes the programs and the extra folder names (usually
    /// [`program_folders`]).
    pub fn new(apps: &[InstalledApp], extra_names: &[String]) -> Self {
        let mut index = InstalledIndex::default();
        for app in apps {
            for text in [Some(&app.name), app.publisher.as_ref()]
                .into_iter()
                .flatten()
            {
                index.add_name(text);
            }
            let paths = [
                app.install_location.clone(),
                app.icon
                    .as_ref()
                    .and_then(|p| p.parent().map(Path::to_path_buf)),
                app.uninstall_command.as_deref().map(|cmd| {
                    let (program, _) = crate::uninstall::split_command(cmd, &|_| false);
                    Path::new(program)
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default()
                }),
            ];
            for path in paths.iter().flatten() {
                for component in path.components() {
                    if let Component::Normal(name) = component {
                        index.add_exact(&name.to_string_lossy());
                    }
                }
            }
        }
        for name in extra_names {
            index.add_name(name);
        }
        index
    }

    fn add_name(&mut self, text: &str) {
        let squashed = squash(text);
        if squashed.len() >= 3 {
            self.names.push(squashed.clone());
            self.exact.insert(squashed);
        }
        let words = words(text);
        if let Some(first) = words.first() {
            self.add_exact(first);
        }
        for word in &words {
            if word.chars().count() >= 4 {
                self.add_exact(word);
            }
        }
        // Words joined without the company form: "Google LLC" → "google".
        self.add_exact(&words.concat());
    }

    fn add_exact(&mut self, text: &str) {
        let squashed = squash(text);
        if !squashed.is_empty() {
            self.exact.insert(squashed);
        }
    }

    /// Whether a folder with this name belongs to an installed program, as
    /// far as can be told. Errs towards `true`.
    pub fn matches(&self, folder: &str) -> bool {
        names_match_folder(folder, &self.exact, &self.names)
    }
}

/// Whether a top-level folder with this name is never a leftover
/// (ignored, or too vague to tell).
pub fn is_ignored_name(name: &str, extra_ignored: &[String]) -> bool {
    let squashed = squash(name);
    name.starts_with('.')
        || name.starts_with('{')
        || squashed.chars().count() < 3
        || IGNORED_FOLDERS
            .iter()
            .chain(
                extra_ignored
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .iter(),
            )
            .any(|ignored| ignored.eq_ignore_ascii_case(name) || squash(ignored) == squashed)
}

/// A folder that looks like an uninstalled program's leftovers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub path: PathBuf,
    pub root: RootKind,
    /// Bytes on disk.
    pub size: u64,
    /// When the folder, or anything directly inside it, last changed, if
    /// known.
    pub modified: Option<SystemTime>,
    /// Always [`Risk::Confirm`].
    pub risk: Risk,
}

/// Options for [`find_leftovers`].
#[derive(Debug, Clone)]
pub struct LeftoverOptions {
    /// Folders smaller than this are not listed. Default 1 MiB.
    pub min_size: u64,
    /// Folders that changed more recently than this are in use and not
    /// listed. Default 7 days.
    pub recent: Duration,
    /// More folder names to ignore (the user's exclusions).
    pub extra_ignored: Vec<String>,
    /// The current time; `None` for the system clock. Set in tests.
    pub now: Option<SystemTime>,
}

impl Default for LeftoverOptions {
    fn default() -> Self {
        LeftoverOptions {
            min_size: 1 << 20,
            recent: Duration::from_secs(7 * 24 * 60 * 60),
            extra_ignored: Vec::new(),
            now: None,
        }
    }
}

/// Looks for leftovers in `roots` (see the module documentation), largest
/// first. Folders whose size `sizes` does not know are skipped.
pub fn find_leftovers(
    roots: &[LeftoverRoot],
    index: &InstalledIndex,
    sizes: &dyn DirSizes,
    options: &LeftoverOptions,
) -> Vec<Leftover> {
    let now = options.now.unwrap_or_else(SystemTime::now);
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root.path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() || is_hidden_system(&meta) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_ignored_name(&name, &options.extra_ignored) || index.matches(&name) {
                continue;
            }
            let path = entry.path();
            let modified = last_change(&path, &meta);
            if modified.is_some_and(|m| now.duration_since(m).unwrap_or_default() < options.recent)
            {
                continue;
            }
            let Some(size) = sizes.size_of(&path) else {
                continue;
            };
            if size < options.min_size {
                continue;
            }
            found.push(Leftover {
                path,
                root: root.kind,
                size,
                modified,
                risk: Risk::Confirm,
            });
        }
    }
    found.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    found
}

/// The latest modification time of the folder and the entries directly
/// inside it. Deeper changes are not seen; this is a cheap hint, not a
/// guarantee.
fn last_change(path: &Path, meta: &fs::Metadata) -> Option<SystemTime> {
    let children = fs::read_dir(path)
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .filter_map(|e| e.metadata().ok()?.modified().ok());
    meta.modified().ok().into_iter().chain(children).max()
}

#[cfg(windows)]
fn is_hidden_system(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
    // Junctions are reparse points; `is_symlink` already covers most.
    const REPARSE_POINT: u32 = 0x400;
    let attrs = meta.file_attributes();
    attrs & HIDDEN_SYSTEM == HIDDEN_SYSTEM || attrs & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_hidden_system(_meta: &fs::Metadata) -> bool {
    false
}

/// Why leftovers could not be recycled.
#[derive(Debug, thiserror::Error)]
pub enum RecycleError {
    /// The path is not a folder directly inside one of the roots, or has
    /// an ignored name; nothing was touched.
    #[error("{} is not a leftover folder", .0.display())]
    NotALeftover(PathBuf),
    #[error(transparent)]
    Action(#[from] ActionError),
}

/// Moves leftover folders to the recycle bin. Each path must be a folder
/// directly inside one of `roots` and not have an ignored name; otherwise
/// nothing is touched. `guard` (the resolved rule set) refuses forbidden
/// paths as for every other action.
pub fn recycle_leftovers(
    paths: &[PathBuf],
    roots: &[LeftoverRoot],
    guard: &dyn Guard,
) -> Result<DeleteReport, RecycleError> {
    for path in paths {
        let in_root = path
            .parent()
            .is_some_and(|parent| roots.iter().any(|r| path_key(&r.path) == path_key(parent)));
        let ignored = path
            .file_name()
            .is_none_or(|name| is_ignored_name(&name.to_string_lossy(), &[]));
        if !in_root || ignored || path.components().any(|c| c == Component::ParentDir) {
            return Err(RecycleError::NotALeftover(path.clone()));
        }
    }
    let plan = DeletePlan::new(paths.to_vec(), guard)?;
    Ok(plan.execute(DeleteMode::RecycleBin, guard)?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::registry::Source;

    fn app(name: &str, publisher: Option<&str>, location: Option<&str>) -> InstalledApp {
        InstalledApp {
            source: Source::Machine,
            key_name: name.into(),
            name: name.into(),
            publisher: publisher.map(str::to_string),
            version: None,
            install_location: location.map(PathBuf::from),
            estimated_size: None,
            uninstall_command: None,
            windows_installer: false,
            icon: None,
            install_date: None,
        }
    }

    fn index() -> InstalledIndex {
        let mut wechat = app(
            "微信",
            Some("Tencent Technology(Shenzhen) Company Limited"),
            None,
        );
        wechat.uninstall_command =
            Some(r#""C:\Program Files\Tencent\WeChat\Uninstall.exe""#.into());
        let mut steam = app("Steam", Some("Valve Corporation"), None);
        steam.icon = Some(PathBuf::from(r"C:\Program Files (x86)\Steam\steam.exe"));
        InstalledIndex::new(
            &[
                app("Mozilla Firefox (x64 zh-CN)", Some("Mozilla"), None),
                app("Google Chrome", Some("Google LLC"), None),
                app(
                    "Microsoft Visual Studio Code",
                    Some("Microsoft Corporation"),
                    None,
                ),
                app("Battle.net", Some("Blizzard Entertainment"), None),
                app(
                    "Everything 1.4.1.1026 (x64)",
                    Some("voidtools"),
                    Some(r"C:\Program Files\Everything"),
                ),
                wechat,
                steam,
            ],
            &["PortableTool".to_string()],
        )
    }

    #[test]
    fn folders_of_installed_programs_match() {
        let index = index();
        for folder in [
            "Mozilla",
            "Google",
            "Battle.net",
            "Blizzard Entertainment",
            "Everything",
            "voidtools",
            "Tencent",
            "WeChat",
            "Steam",
            "Valve",
            "Firefox",
            "PortableTool",
            "Visual Studio Code",
        ] {
            assert!(index.matches(folder), "{folder} should match");
        }
    }

    #[test]
    fn folders_of_unknown_programs_do_not_match() {
        let index = index();
        for folder in [
            "Spotify",
            "Zoom",
            "Thunder Network",
            "NetEase",
            "Opera Software",
        ] {
            assert!(!index.matches(folder), "{folder} should not match");
        }
    }

    #[test]
    fn ignores_shared_and_vague_folders() {
        for name in [
            "Microsoft",
            "packages",
            "TEMP",
            "Package Cache",
            "NVIDIA Corporation",
            ".vscode",
            "{3F2A0C1B-0000-0000-0000-000000000000}",
            "ab",
            "diskmate",
        ] {
            assert!(is_ignored_name(name, &[]), "{name} should be ignored");
        }
        assert!(!is_ignored_name("Spotify", &[]));
        assert!(is_ignored_name("Spotify", &["spotify".to_string()]));
    }

    #[test]
    fn finds_leftovers_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let roaming = dir.path().join("Roaming");
        let local = dir.path().join("Local");
        for folder in ["Spotify", "Mozilla", "Microsoft", "Zoom", "Tiny", ".cache"] {
            fs::create_dir_all(roaming.join(folder)).unwrap();
        }
        fs::create_dir_all(local.join("NetEase")).unwrap();
        fs::write(roaming.join("not-a-folder.txt"), "x").unwrap();
        let sizes: HashMap<PathBuf, u64> = [
            (roaming.join("Spotify"), 300 << 20),
            (roaming.join("Mozilla"), 900 << 20),
            (roaming.join("Microsoft"), 900 << 20),
            (roaming.join("Zoom"), 5 << 20),
            (roaming.join("Tiny"), 1 << 10),
            (roaming.join(".cache"), 900 << 20),
            (local.join("NetEase"), 50 << 20),
        ]
        .into();
        let roots = [
            LeftoverRoot {
                kind: RootKind::RoamingAppData,
                path: roaming.clone(),
            },
            LeftoverRoot {
                kind: RootKind::LocalAppData,
                path: local.clone(),
            },
        ];
        let later = LeftoverOptions {
            now: Some(SystemTime::now() + Duration::from_secs(30 * 24 * 60 * 60)),
            ..LeftoverOptions::default()
        };
        // Just created: in use, so nothing is listed yet.
        assert!(find_leftovers(&roots, &index(), &sizes, &LeftoverOptions::default()).is_empty());
        let found = find_leftovers(&roots, &index(), &sizes, &later);
        let got: Vec<_> = found
            .iter()
            .map(|l| {
                (
                    l.path.file_name().unwrap().to_string_lossy().into_owned(),
                    l.root,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("Spotify".to_string(), RootKind::RoamingAppData),
                ("NetEase".to_string(), RootKind::LocalAppData),
                ("Zoom".to_string(), RootKind::RoamingAppData),
            ]
        );
        assert!(found.iter().all(|l| l.risk == Risk::Confirm));
    }

    #[test]
    fn recycles_only_folders_directly_in_a_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Roaming");
        fs::create_dir_all(root.join("Spotify").join("Data")).unwrap();
        fs::create_dir_all(root.join("Microsoft")).unwrap();
        let roots = [LeftoverRoot {
            kind: RootKind::RoamingAppData,
            path: root.clone(),
        }];
        let guard = diskmate_actions::NoForbiddenRules;
        for bad in [
            root.join("Spotify").join("Data"),
            root.join("Microsoft"),
            dir.path().join("Elsewhere"),
            root.join("..").join("Roaming").join("Spotify"),
        ] {
            let err = recycle_leftovers(std::slice::from_ref(&bad), &roots, &guard).unwrap_err();
            assert!(matches!(err, RecycleError::NotALeftover(_)), "{bad:?}");
        }
        assert!(root.join("Spotify").exists());
    }
}
