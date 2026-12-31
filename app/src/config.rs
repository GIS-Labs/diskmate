//! User configuration stored in `config.toml`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Interface language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Follow the system language.
    #[default]
    Auto,
    /// Simplified Chinese.
    Zh,
    /// English.
    En,
}

/// Light or dark interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follow the Windows setting.
    #[default]
    System,
    /// Always dark.
    Dark,
    /// Always light.
    Light,
}

impl Theme {
    /// Index used by the UI.
    pub fn index(self) -> i32 {
        match self {
            Theme::System => 0,
            Theme::Dark => 1,
            Theme::Light => 2,
        }
    }

    /// Inverse of [`Theme::index`]; unknown indices follow the system.
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Theme::Dark,
            2 => Theme::Light,
            _ => Theme::System,
        }
    }
}

/// Default low-space threshold: warn when the system drive has less than
/// this many GB free.
pub const DEFAULT_LOW_SPACE_GB: u64 = 20;

/// Contents of `config.toml`. Missing fields fall back to their defaults.
///
/// Starting with Windows is not stored here: the `Run` registry value is the
/// only record of it (see `autostart`), so turning it off in Task Manager or
/// moving the program cannot leave the two out of step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Interface language.
    pub language: Language,
    /// Light or dark interface.
    pub theme: Theme,
    /// Directories the scanner should skip.
    pub exclude_dirs: Vec<PathBuf>,
    /// Show the notification area (tray) icon while diskmate runs. Low-space
    /// notifications come from this icon, so they need it on.
    pub tray: bool,
    /// Closing the main window hides it to the tray instead of quitting.
    pub close_to_tray: bool,
    /// Notify when the system drive has less than this many GB free; 0 turns
    /// the notification off.
    pub low_space_gb: u64,
    /// How many growth-tracking snapshots to keep per drive (at least 1).
    pub snapshot_keep: usize,
    /// Rules the user chose to ignore ("Ignore, don't show again"): their
    /// findings are not listed, ticked or suggested.
    pub ignored_rules: Vec<String>,
    /// The first-start guide was shown (finished or skipped).
    pub onboarded: bool,
    /// Reading a whole drive starts with the UAC prompt instead of asking
    /// whether to authorize first (see `read_rights`).
    pub always_authorize: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: Language::default(),
            theme: Theme::default(),
            exclude_dirs: Vec::new(),
            snapshot_keep: diskmate_growth::DEFAULT_KEEP,
            tray: true,
            close_to_tray: false,
            low_space_gb: DEFAULT_LOW_SPACE_GB,
            ignored_rules: Vec::new(),
            onboarded: false,
            always_authorize: false,
        }
    }
}

impl Config {
    /// Parses a config from TOML text.
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).context("invalid config file")
    }

    /// Serializes the config to TOML text.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("cannot serialize config")
    }

    /// Reads the config at `path`.
    ///
    /// - If the file does not exist, writes the default config there and returns it.
    /// - If the file cannot be parsed, logs a warning and returns the default
    ///   config without overwriting the user's file.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                config.save(path)?;
                tracing::info!(path = %path.display(), "created default config file");
                return Ok(config);
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("cannot read config file {}", path.display()));
            }
        };

        match Self::from_toml(&text) {
            Ok(config) => Ok(config),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %format!("{err:#}"),
                    "config file is invalid, using defaults"
                );
                Ok(Self::default())
            }
        }
    }

    /// Writes the config to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create directory {}", parent.display()))?;
        }
        std::fs::write(path, self.to_toml()?)
            .with_context(|| format!("cannot write config file {}", path.display()))
    }
}

/// The config of the running app: one copy shared by everything that
/// changes a setting, written back to `config.toml` after each change.
pub struct Store {
    path: PathBuf,
    config: RefCell<Config>,
}

impl Store {
    pub fn new(config: Config, path: PathBuf) -> Self {
        Self {
            path,
            config: RefCell::new(config),
        }
    }

    /// A copy of the current settings.
    pub fn get(&self) -> Config {
        self.config.borrow().clone()
    }

    /// Changes the settings and saves them. A failed save is logged; the
    /// change still applies until diskmate exits.
    pub fn update(&self, change: impl FnOnce(&mut Config)) {
        let mut config = self.config.borrow_mut();
        let before = config.clone();
        change(&mut config);
        if *config == before {
            return;
        }
        if let Err(err) = config.save(&self.path) {
            tracing::warn!(error = %format!("{err:#}"), "cannot save the settings");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::from_toml("").unwrap(), Config::default());
    }

    #[test]
    fn parses_all_fields() {
        let text = r#"
            language = "zh"
            theme = "dark"
            exclude_dirs = ['D:\data', 'C:\Projects']
            snapshot_keep = 30
        "#;
        let config = Config::from_toml(text).unwrap();
        assert_eq!(config.language, Language::Zh);
        assert_eq!(config.theme, Theme::Dark);
        assert_eq!(
            config.exclude_dirs,
            vec![PathBuf::from(r"D:\data"), PathBuf::from(r"C:\Projects")]
        );
        assert_eq!(config.snapshot_keep, 30);
    }

    #[test]
    fn keeps_ten_snapshots_by_default() {
        // Also for config files written before the setting existed.
        let config = Config::from_toml(r#"language = "en""#).unwrap();
        assert_eq!(config.snapshot_keep, 10);
    }

    #[test]
    fn files_without_a_theme_follow_the_system() {
        // Config files written before the theme setting existed.
        let config = Config::from_toml(r#"language = "en""#).unwrap();
        assert_eq!(config.theme, Theme::System);
    }

    #[test]
    fn background_defaults() {
        // Decided for v0.3: tray on, alert below 20 GB, closing quits.
        let config = Config::from_toml(r#"language = "en""#).unwrap();
        assert!(config.tray);
        assert!(!config.close_to_tray);
        assert_eq!(config.low_space_gb, 20);
    }

    #[test]
    fn parses_background_settings() {
        let text = "tray = false\nclose_to_tray = true\nlow_space_gb = 0\n";
        let config = Config::from_toml(text).unwrap();
        assert!(!config.tray);
        assert!(config.close_to_tray);
        assert_eq!(config.low_space_gb, 0);
    }

    #[test]
    fn older_files_show_the_guide_and_ignore_nothing() {
        let config = Config::from_toml(r#"language = "en""#).unwrap();
        assert!(config.ignored_rules.is_empty());
        assert!(!config.onboarded);
    }

    #[test]
    fn older_files_ask_before_authorizing() {
        // Config files written before the setting existed.
        let config = Config::from_toml(r#"language = "en""#).unwrap();
        assert!(!config.always_authorize);
        let config = Config::from_toml("always_authorize = true").unwrap();
        assert!(config.always_authorize);
    }

    #[test]
    fn theme_indices_round_trip() {
        for theme in [Theme::System, Theme::Dark, Theme::Light] {
            assert_eq!(Theme::from_index(theme.index()), theme);
        }
        assert_eq!(Theme::from_index(9), Theme::System);
    }

    #[test]
    fn rejects_unknown_language() {
        assert!(Config::from_toml(r#"language = "fr""#).is_err());
    }

    #[test]
    fn round_trips() {
        let config = Config {
            language: Language::En,
            theme: Theme::Light,
            exclude_dirs: vec![PathBuf::from(r"C:\Temp\keep")],
            tray: false,
            close_to_tray: true,
            low_space_gb: 50,
            snapshot_keep: 3,
            ignored_rules: vec!["npm-cache".into()],
            onboarded: true,
            always_authorize: true,
        };
        let text = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), config);
    }

    #[test]
    fn store_saves_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = Store::new(Config::default(), path.clone());
        store.update(|c| c.low_space_gb = 35);
        assert_eq!(store.get().low_space_gb, 35);
        let saved = Config::from_toml(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved.low_space_gb, 35);
    }

    #[test]
    fn creates_default_file_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        let config = Config::load_or_create(&path).unwrap();
        assert_eq!(config, Config::default());
        assert!(path.exists());
    }

    #[test]
    fn invalid_file_falls_back_to_defaults_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "language = [").unwrap();
        let config = Config::load_or_create(&path).unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "language = [");
    }
}
