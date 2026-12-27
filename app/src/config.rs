//! User configuration stored in `config.toml`.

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

/// Contents of `config.toml`. Missing fields fall back to their defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Interface language.
    pub language: Language,
    /// Light or dark interface.
    pub theme: Theme,
    /// Directories the scanner should skip.
    pub exclude_dirs: Vec<PathBuf>,
    /// How many growth-tracking snapshots to keep per drive (at least 1).
    pub snapshot_keep: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: Language::default(),
            theme: Theme::default(),
            exclude_dirs: Vec::new(),
            snapshot_keep: diskmate_growth::DEFAULT_KEEP,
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
            snapshot_keep: 3,
        };
        let text = config.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), config);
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
