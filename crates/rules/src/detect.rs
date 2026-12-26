//! Detection conditions and access to the machine's environment.

use std::path::Path;
use std::time::SystemTime;

/// What the rule engine needs to know about the machine besides the file
/// system: environment variables and the registry. Tests substitute a fake.
pub trait Environment {
    /// Value of an environment variable. Names are passed in upper case.
    fn var(&self, name: &str) -> Option<String>;

    /// Whether a registry key exists. Always `false` outside Windows.
    fn registry_key_exists(&self, key: &RegistryKey) -> bool;

    /// The current time, used by the `older_than_days` filter.
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// The real environment of the running process.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEnvironment;

impl Environment for SystemEnvironment {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    #[cfg(windows)]
    fn registry_key_exists(&self, key: &RegistryKey) -> bool {
        use winreg::enums::{
            HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ,
        };
        let root = match key.root {
            RegistryRoot::LocalMachine => HKEY_LOCAL_MACHINE,
            RegistryRoot::CurrentUser => HKEY_CURRENT_USER,
            RegistryRoot::ClassesRoot => HKEY_CLASSES_ROOT,
            RegistryRoot::Users => HKEY_USERS,
        };
        winreg::RegKey::predef(root)
            .open_subkey_with_flags(&key.subkey, KEY_READ)
            .is_ok()
    }

    #[cfg(not(windows))]
    fn registry_key_exists(&self, _key: &RegistryKey) -> bool {
        false
    }
}

/// A registry hive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegistryRoot {
    LocalMachine,
    CurrentUser,
    ClassesRoot,
    Users,
}

/// A registry key such as `HKLM\SOFTWARE\Docker Inc.`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegistryKey {
    pub root: RegistryRoot,
    /// Path below the root, separated with `\`.
    pub subkey: String,
}

impl RegistryKey {
    /// Parses `ROOT\sub\key`. `ROOT` is `HKLM`, `HKCU`, `HKCR`, `HKU` or the
    /// long form (`HKEY_LOCAL_MACHINE`, ...). `/` is accepted as a separator.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let normalized = raw.trim().replace('/', "\\");
        let (root, subkey) = normalized
            .split_once('\\')
            .unwrap_or((normalized.as_str(), ""));
        let root = match root.to_ascii_uppercase().as_str() {
            "HKLM" | "HKEY_LOCAL_MACHINE" => RegistryRoot::LocalMachine,
            "HKCU" | "HKEY_CURRENT_USER" => RegistryRoot::CurrentUser,
            "HKCR" | "HKEY_CLASSES_ROOT" => RegistryRoot::ClassesRoot,
            "HKU" | "HKEY_USERS" => RegistryRoot::Users,
            _ => {
                return Err(format!(
                    "registry key `{raw}` must start with HKLM, HKCU, HKCR or HKU"
                ))
            }
        };
        let subkey = subkey.trim_matches('\\');
        if subkey.is_empty() {
            return Err(format!(
                "registry key `{raw}` needs a path below the root, e.g. `HKCU\\Software\\Foo`"
            ));
        }
        Ok(Self {
            root,
            subkey: subkey.to_string(),
        })
    }
}

/// Default `PATHEXT` on Windows, used when the variable is not set.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// Whether `name` is a program that can be found on `PATH`. On Windows the
/// extensions in `PATHEXT` are tried too, so `npm` finds `npm.cmd`.
pub(crate) fn command_exists(name: &str, env: &dyn Environment) -> bool {
    let Some(path) = env.var("PATH") else {
        return false;
    };
    let pathext = env
        .var("PATHEXT")
        .or_else(|| cfg!(windows).then(|| DEFAULT_PATHEXT.to_string()))
        .unwrap_or_default();

    let mut candidates = vec![name.to_string()];
    for ext in pathext.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        candidates.push(format!("{name}{}", ext.to_ascii_lowercase()));
        candidates.push(format!("{name}{}", ext.to_ascii_uppercase()));
    }

    std::env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| candidates.iter().any(|c| is_file(&dir.join(c))))
}

fn is_file(path: &Path) -> bool {
    path.metadata().map(|m| m.is_file()).unwrap_or(false)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    /// An environment made up for tests.
    #[derive(Debug, Default)]
    pub(crate) struct FakeEnv {
        vars: HashMap<String, String>,
        keys: HashSet<RegistryKey>,
        now: Option<SystemTime>,
    }

    impl FakeEnv {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        pub(crate) fn var(mut self, name: &str, value: &str) -> Self {
            self.vars
                .insert(name.to_ascii_uppercase(), value.to_string());
            self
        }

        pub(crate) fn key(mut self, key: &str) -> Self {
            self.keys.insert(RegistryKey::parse(key).unwrap());
            self
        }

        pub(crate) fn now(mut self, now: SystemTime) -> Self {
            self.now = Some(now);
            self
        }
    }

    impl Environment for FakeEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.vars.get(&name.to_ascii_uppercase()).cloned()
        }

        fn registry_key_exists(&self, key: &RegistryKey) -> bool {
            self.keys.contains(key)
        }

        fn now(&self) -> SystemTime {
            self.now.unwrap_or_else(SystemTime::now)
        }
    }

    #[test]
    fn parses_registry_keys() {
        let key = RegistryKey::parse(r"HKLM\SOFTWARE\Docker Inc.\").unwrap();
        assert_eq!(key.root, RegistryRoot::LocalMachine);
        assert_eq!(key.subkey, r"SOFTWARE\Docker Inc.");

        let key = RegistryKey::parse("hkey_current_user/Software/Tencent").unwrap();
        assert_eq!(key.root, RegistryRoot::CurrentUser);
        assert_eq!(key.subkey, r"Software\Tencent");

        assert!(RegistryKey::parse(r"HKXX\Software").is_err());
        assert!(RegistryKey::parse("HKCU").is_err());
        assert!(RegistryKey::parse(r"HKCU\").is_err());
    }

    #[test]
    fn finds_commands_on_path_with_pathext() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("npm.cmd"), b"").unwrap();
        std::fs::write(bin.join("plain"), b"").unwrap();
        std::fs::create_dir(bin.join("adir")).unwrap();

        let path = std::env::join_paths([dir.path().join("empty"), bin.clone()])
            .unwrap()
            .into_string()
            .unwrap();
        let env = FakeEnv::new()
            .var("PATH", &path)
            .var("PATHEXT", ".EXE;.CMD");

        assert!(command_exists("npm", &env));
        assert!(command_exists("plain", &env));
        assert!(!command_exists("pip", &env));
        assert!(
            !command_exists("adir", &env),
            "directories are not commands"
        );
        assert!(!command_exists("npm", &FakeEnv::new()), "no PATH set");
    }

    #[cfg(windows)]
    #[test]
    fn real_registry_lookup() {
        let env = SystemEnvironment;
        let present =
            RegistryKey::parse(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion").unwrap();
        let absent =
            RegistryKey::parse(r"HKCU\Software\diskmate-test-key-that-does-not-exist").unwrap();
        assert!(env.registry_key_exists(&present));
        assert!(!env.registry_key_exists(&absent));
    }
}
