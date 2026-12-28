//! Installed programs, read from the registry's `Uninstall` keys: the same
//! list "Programs and Features" shows.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// Where an entry was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`, 64-bit
    /// view: programs installed for all users (64-bit, or any program on a
    /// 32-bit Windows).
    Machine,
    /// The same key in the 32-bit view (`WOW6432Node`): 32-bit programs
    /// installed for all users.
    Machine32,
    /// `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall`: programs
    /// installed for the current user only.
    User,
}

impl Source {
    /// The registry path of the `Uninstall` key, for display and logs.
    pub fn key_path(self) -> &'static str {
        match self {
            Source::Machine => r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            Source::Machine32 => {
                r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"
            }
            Source::User => r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        }
    }
}

/// A registry value, as far as the `Uninstall` entries need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    /// `REG_SZ` or `REG_EXPAND_SZ` (not yet expanded).
    Str(String),
    /// `REG_DWORD`.
    Dword(u32),
}

/// One subkey of an `Uninstall` key, before it is interpreted. Built by
/// [`installed_apps`] from the registry, or by hand in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub source: Source,
    /// Name of the subkey: a product code (`{GUID}`) for Windows Installer
    /// packages, otherwise any name the installer chose.
    pub key_name: String,
    /// Values by name. Names are compared ignoring ASCII case.
    pub values: BTreeMap<String, RegValue>,
}

impl RawEntry {
    /// An entry without values.
    pub fn new(source: Source, key_name: impl Into<String>) -> Self {
        RawEntry {
            source,
            key_name: key_name.into(),
            values: BTreeMap::new(),
        }
    }

    /// Adds a value; for building entries in tests.
    pub fn with(mut self, name: &str, value: RegValue) -> Self {
        self.values.insert(name.to_ascii_lowercase(), value);
        self
    }

    fn string(&self, name: &str) -> Option<&str> {
        match self.values.get(&name.to_ascii_lowercase()) {
            Some(RegValue::Str(s)) => Some(s.trim()).filter(|s| !s.is_empty()),
            _ => None,
        }
    }

    fn dword(&self, name: &str) -> Option<u32> {
        match self.values.get(&name.to_ascii_lowercase()) {
            Some(RegValue::Dword(v)) => Some(*v),
            // Some installers write numbers as strings.
            Some(RegValue::Str(s)) => s.trim().parse().ok(),
            None => None,
        }
    }
}

/// The value names [`parse_entry`] reads.
pub const VALUE_NAMES: &[&str] = &[
    "DisplayName",
    "Publisher",
    "DisplayVersion",
    "InstallLocation",
    "EstimatedSize",
    "UninstallString",
    "DisplayIcon",
    "SystemComponent",
    "WindowsInstaller",
    "ParentKeyName",
    "ReleaseType",
    "InstallDate",
];

/// An installed program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub source: Source,
    /// Name of the registry subkey; with [`source`](Self::source) it
    /// identifies the entry.
    pub key_name: String,
    /// `DisplayName`.
    pub name: String,
    /// `Publisher`.
    pub publisher: Option<String>,
    /// `DisplayVersion`.
    pub version: Option<String>,
    /// `InstallLocation`, unquoted and with environment variables expanded.
    /// Installers fill it in carelessly: it may be missing, point to a
    /// shared folder such as `C:\Program Files`, or to a folder that no
    /// longer exists. [`crate::rank`] decides whether to trust it.
    pub install_location: Option<PathBuf>,
    /// `EstimatedSize` (written in KiB), in bytes. The installer's guess at
    /// install time; often stale or missing.
    pub estimated_size: Option<u64>,
    /// `UninstallString`: the command that starts the (interactive)
    /// uninstaller.
    pub uninstall_command: Option<String>,
    /// `WindowsInstaller = 1`: an MSI package, uninstalled with
    /// `msiexec /x {product code}`.
    pub windows_installer: bool,
    /// The executable of `DisplayIcon`, without the icon index.
    pub icon: Option<PathBuf>,
    /// `InstallDate` as `(year, month, day)`, when it is a valid
    /// `YYYYMMDD` date.
    pub install_date: Option<(u16, u8, u8)>,
}

impl InstalledApp {
    /// Product code for Windows Installer packages (the key name, when it
    /// looks like `{GUID}`).
    pub fn product_code(&self) -> Option<&str> {
        (self.windows_installer && is_guid(&self.key_name)).then_some(self.key_name.as_str())
    }
}

/// Turns one `Uninstall` subkey into an [`InstalledApp`], or `None` when
/// "Programs and Features" would not list it either:
///
/// - no `DisplayName`;
/// - `SystemComponent = 1` (parts of other products, runtimes' internals);
/// - an update or hotfix (`ParentKeyName` set, or `ReleaseType` is
///   `Update`, `Hotfix`, `Security Update` or `Service Pack`);
/// - nothing to uninstall it with (no `UninstallString` and not an MSI
///   package).
///
/// `env` looks up environment variables for `%VAR%` in paths.
pub fn parse_entry(entry: &RawEntry, env: &dyn Fn(&str) -> Option<String>) -> Option<InstalledApp> {
    let name = entry.string("DisplayName")?;
    if entry.dword("SystemComponent") == Some(1) || entry.string("ParentKeyName").is_some() {
        return None;
    }
    if let Some(kind) = entry.string("ReleaseType") {
        let kind = kind.to_ascii_lowercase();
        if ["update", "hotfix", "security update", "service pack"].contains(&kind.as_str()) {
            return None;
        }
    }
    let windows_installer = entry.dword("WindowsInstaller") == Some(1);
    let uninstall_command = entry.string("UninstallString").map(str::to_string);
    if uninstall_command.is_none() && !windows_installer {
        return None;
    }
    let install_location = entry
        .string("InstallLocation")
        .map(|raw| clean_path(raw, env))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let icon = entry
        .string("DisplayIcon")
        .map(|raw| clean_path(strip_icon_index(raw), env))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    Some(InstalledApp {
        source: entry.source,
        key_name: entry.key_name.clone(),
        name: name.to_string(),
        publisher: entry.string("Publisher").map(str::to_string),
        version: entry.string("DisplayVersion").map(str::to_string),
        install_location,
        estimated_size: entry
            .dword("EstimatedSize")
            .filter(|&kib| kib > 0)
            .map(|kib| u64::from(kib) * 1024),
        uninstall_command,
        windows_installer,
        icon,
        install_date: entry.string("InstallDate").and_then(parse_date),
    })
}

/// `InstallDate` is written as `YYYYMMDD`; some installers add spaces or
/// write other formats, which are ignored.
fn parse_date(raw: &str) -> Option<(u16, u8, u8)> {
    let raw = raw.trim();
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u16 = raw[..4].parse().ok()?;
    let month: u8 = raw[4..6].parse().ok()?;
    let day: u8 = raw[6..].parse().ok()?;
    ((1980..=2200).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day))
        .then_some((year, month, day))
}

/// Parses all entries and drops duplicates: a program registered in more
/// than one place (same name and version) is listed once, from the first
/// entry. Entries are kept in the given order.
pub fn parse_entries(
    entries: &[RawEntry],
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<InstalledApp> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter_map(|e| parse_entry(e, env))
        .filter(|app| {
            seen.insert((
                app.name.to_lowercase(),
                app.version.as_deref().unwrap_or("").to_lowercase(),
            ))
        })
        .collect()
}

/// Reads the installed programs from the registry (all three `Uninstall`
/// keys) and parses them with [`parse_entries`]. Empty outside Windows.
pub fn installed_apps() -> Vec<InstalledApp> {
    let env = |name: &str| std::env::var(name).ok();
    parse_entries(&read_entries(), &env)
}

/// Reads the raw entries of all three `Uninstall` keys, machine (64-bit
/// view) first, then the 32-bit view, then the current user. Keys that
/// cannot be opened are skipped.
#[cfg(windows)]
pub fn read_entries() -> Vec<RawEntry> {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    };
    use winreg::RegKey;

    const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let sources = [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY, Source::Machine),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY, Source::Machine32),
        (HKEY_CURRENT_USER, 0, Source::User),
    ];
    let mut entries = Vec::new();
    for (hive, view, source) in sources {
        let flags = KEY_READ | view;
        let Ok(uninstall) = RegKey::predef(hive).open_subkey_with_flags(SUBKEY, flags) else {
            continue;
        };
        for key_name in uninstall.enum_keys().flatten() {
            let Ok(key) = uninstall.open_subkey_with_flags(&key_name, flags) else {
                continue;
            };
            let mut entry = RawEntry::new(source, key_name);
            for name in VALUE_NAMES {
                if let Ok(v) = key.get_value::<u32, _>(name) {
                    entry = entry.with(name, RegValue::Dword(v));
                } else if let Ok(v) = key.get_value::<String, _>(name) {
                    entry = entry.with(name, RegValue::Str(v));
                }
            }
            entries.push(entry);
        }
    }
    entries
}

/// Outside Windows there is no registry.
#[cfg(not(windows))]
pub fn read_entries() -> Vec<RawEntry> {
    Vec::new()
}

/// Removes surrounding quotes and a trailing separator, and expands
/// `%VAR%`.
fn clean_path(raw: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let unquoted = raw.trim().trim_matches('"').trim();
    let expanded = expand_env(unquoted, env);
    let trimmed = expanded.trim_end_matches(['\\', '/']);
    // Keep `C:\` a root rather than turning it into the relative `C:`.
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

/// `"C:\x\app.exe",0` → `"C:\x\app.exe"`.
fn strip_icon_index(raw: &str) -> &str {
    let raw = raw.trim();
    match raw.rsplit_once(',') {
        Some((path, index)) if index.trim().trim_start_matches('-').parse::<u32>().is_ok() => path,
        _ => raw,
    }
}

/// Expands `%NAME%` with `env`; unknown variables are left as they are.
pub(crate) fn expand_env(s: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match env(&name.to_ascii_uppercase()).or_else(|| env(name)) {
                    Some(value) => out.push_str(&value),
                    None => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && b[1..37].iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> RegValue {
        RegValue::Str(v.into())
    }

    fn env(name: &str) -> Option<String> {
        match name {
            "PROGRAMFILES" => Some(r"C:\Program Files".into()),
            "LOCALAPPDATA" => Some(r"C:\Users\u\AppData\Local".into()),
            _ => None,
        }
    }

    fn app(entry: RawEntry) -> Option<InstalledApp> {
        parse_entry(&entry, &env)
    }

    #[test]
    fn parses_a_typical_entry() {
        let entry = RawEntry::new(Source::Machine, "7-Zip")
            .with("DisplayName", s("7-Zip 24.08 (x64)"))
            .with("Publisher", s("Igor Pavlov"))
            .with("DisplayVersion", s("24.08"))
            .with("InstallLocation", s(r#""%ProgramFiles%\7-Zip\""#))
            .with("EstimatedSize", RegValue::Dword(5_800))
            .with(
                "UninstallString",
                s(r#""C:\Program Files\7-Zip\Uninstall.exe""#),
            )
            .with("DisplayIcon", s(r#""C:\Program Files\7-Zip\7zFM.exe",0"#))
            .with("InstallDate", s("20250302"));
        let app = app(entry).unwrap();
        assert_eq!(app.install_date, Some((2025, 3, 2)));
        assert_eq!(app.name, "7-Zip 24.08 (x64)");
        assert_eq!(app.publisher.as_deref(), Some("Igor Pavlov"));
        assert_eq!(app.version.as_deref(), Some("24.08"));
        assert_eq!(
            app.install_location,
            Some(PathBuf::from(r"C:\Program Files\7-Zip"))
        );
        assert_eq!(app.estimated_size, Some(5_800 * 1024));
        assert_eq!(
            app.icon,
            Some(PathBuf::from(r"C:\Program Files\7-Zip\7zFM.exe"))
        );
        assert!(!app.windows_installer);
        assert_eq!(app.product_code(), None);
    }

    #[test]
    fn install_dates_must_be_yyyymmdd() {
        assert_eq!(parse_date("20261231"), Some((2026, 12, 31)));
        assert_eq!(parse_date(" 20240101 "), Some((2024, 1, 1)));
        assert_eq!(parse_date("2024-01-01"), None);
        assert_eq!(parse_date("20241301"), None);
        assert_eq!(parse_date("19000101"), None);
        assert_eq!(parse_date(""), None);
    }

    #[test]
    fn skips_what_programs_and_features_hides() {
        let base = || {
            RawEntry::new(Source::Machine, "x")
                .with("DisplayName", s("X"))
                .with("UninstallString", s("x.exe"))
        };
        assert!(app(base()).is_some());
        assert!(app(RawEntry::new(Source::Machine, "x").with("UninstallString", s("x"))).is_none());
        assert!(app(base().with("DisplayName", s("   "))).is_none());
        assert!(app(base().with("SystemComponent", RegValue::Dword(1))).is_none());
        assert!(app(base().with("SystemComponent", RegValue::Dword(0))).is_some());
        assert!(app(base().with("ParentKeyName", s("Office"))).is_none());
        assert!(app(base().with("ReleaseType", s("Security Update"))).is_none());
        assert!(app(base().with("ReleaseType", s("hotfix"))).is_none());
        let no_command = RawEntry::new(Source::User, "y").with("DisplayName", s("Y"));
        assert!(app(no_command.clone()).is_none());
        assert!(app(no_command.with("WindowsInstaller", RegValue::Dword(1))).is_some());
    }

    #[test]
    fn reads_msi_product_codes_and_odd_values() {
        let code = "{23170F69-40C1-2702-2408-000001000000}";
        let entry = RawEntry::new(Source::Machine32, code)
            .with("DisplayName", s("Tool"))
            .with("WindowsInstaller", RegValue::Dword(1))
            .with("EstimatedSize", s("2048"))
            .with("InstallLocation", s(""))
            .with("DisplayIcon", s(r"%LocalAppData%\Tool\tool.ico"));
        let app = app(entry).unwrap();
        assert_eq!(app.product_code(), Some(code));
        assert_eq!(app.estimated_size, Some(2048 * 1024));
        assert_eq!(app.install_location, None);
        assert_eq!(
            app.icon,
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\Tool\tool.ico"))
        );
        let not_msi = RawEntry::new(Source::Machine, code)
            .with("DisplayName", s("Tool"))
            .with("UninstallString", s("u.exe"));
        assert_eq!(parse_entry(&not_msi, &env).unwrap().product_code(), None);
    }

    #[test]
    fn zero_size_is_unknown_and_roots_stay_roots() {
        let entry = RawEntry::new(Source::Machine, "z")
            .with("DisplayName", s("Z"))
            .with("UninstallString", s("z.exe"))
            .with("EstimatedSize", RegValue::Dword(0))
            .with("InstallLocation", s(r"D:\"));
        let app = app(entry).unwrap();
        assert_eq!(app.estimated_size, None);
        assert_eq!(app.install_location, Some(PathBuf::from(r"D:\")));
    }

    #[test]
    fn drops_duplicates_across_sources() {
        let entry = |source, version: &str| {
            RawEntry::new(source, "k")
                .with("DisplayName", s("Same App"))
                .with("DisplayVersion", s(version))
                .with("UninstallString", s("u.exe"))
        };
        let apps = parse_entries(
            &[
                entry(Source::Machine, "1.0"),
                entry(Source::Machine32, "1.0"),
                entry(Source::User, "2.0"),
            ],
            &env,
        );
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].source, Source::Machine);
        assert_eq!(apps[1].source, Source::User);
    }

    #[test]
    fn expands_environment_variables() {
        assert_eq!(
            expand_env(r"%ProgramFiles%\a %unknown% 100%", &env),
            r"C:\Program Files\a %unknown% 100%"
        );
        assert_eq!(expand_env("%%", &env), "%%");
    }

    #[test]
    fn recognises_guids() {
        assert!(is_guid("{23170F69-40C1-2702-2408-000001000000}"));
        assert!(!is_guid("{23170F69-40C1-2702-2408-00000100000}"));
        assert!(!is_guid("23170F69-40C1-2702-2408-000001000000"));
    }
}
