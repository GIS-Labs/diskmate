//! Path patterns: `%VAR%` expansion and wildcards.

use std::path::PathBuf;

use glob::MatchOptions;

use crate::detect::Environment;

/// One piece of a path pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// Text taken as written. May contain the wildcards `*`, `?`, `**` and
    /// `[...]`.
    Literal(String),
    /// An environment variable, `%NAME%`. Its value is used literally:
    /// wildcard characters in it are not special.
    Var(String),
}

/// A path from a rule file, such as `%LOCALAPPDATA%/npm-cache` or
/// `C:\Users\*\AppData\Local\Temp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPattern {
    raw: String,
    segments: Vec<Segment>,
}

impl PathPattern {
    /// Parses and validates a pattern.
    ///
    /// The pattern must be absolute: it starts with a drive (`C:`), a UNC
    /// prefix (`\\`) or an environment variable. `..` components are not
    /// allowed.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Err("path is empty".into());
        }
        if raw != raw.trim() {
            return Err(format!("path `{raw}` has leading or trailing spaces"));
        }

        let mut segments = Vec::new();
        let mut rest = raw;
        while let Some(start) = rest.find('%') {
            if start > 0 {
                segments.push(Segment::Literal(rest[..start].to_string()));
            }
            let after = &rest[start + 1..];
            let end = after
                .find('%')
                .ok_or_else(|| format!("path `{raw}` has an unclosed `%`"))?;
            let name = &after[..end];
            if name.is_empty() {
                return Err(format!("path `{raw}` has an empty variable name `%%`"));
            }
            if !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
            {
                return Err(format!(
                    "path `{raw}`: `%{name}%` is not a valid environment variable name"
                ));
            }
            segments.push(Segment::Var(name.to_ascii_uppercase()));
            rest = &after[end + 1..];
        }
        if !rest.is_empty() {
            segments.push(Segment::Literal(rest.to_string()));
        }

        let absolute = match segments.first() {
            Some(Segment::Var(_)) => true,
            Some(Segment::Literal(text)) => is_absolute_literal(text),
            None => false,
        };
        if !absolute {
            return Err(format!(
                "path `{raw}` must be absolute: start with a drive like `C:/` or a variable like `%USERPROFILE%`"
            ));
        }
        if raw.split(['/', '\\']).any(|part| part == "..") {
            return Err(format!("path `{raw}` must not contain `..`"));
        }

        Ok(Self {
            raw: raw.to_string(),
            segments,
        })
    }

    /// The pattern as written in the rule file.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Whether the written part of the pattern contains wildcards.
    pub fn has_wildcards(&self) -> bool {
        self.segments.iter().any(|segment| match segment {
            Segment::Literal(text) => text.contains(['*', '?', '[']),
            Segment::Var(_) => false,
        })
    }

    /// Replaces `%VAR%` with values from `env` and returns a glob pattern
    /// using `/` as the separator.
    ///
    /// Returns `None` when a variable is not set or is empty: the path does
    /// not apply on this machine.
    pub fn expand(&self, env: &dyn Environment) -> Option<String> {
        let mut out = String::new();
        for segment in &self.segments {
            match segment {
                Segment::Literal(text) => out.push_str(text),
                Segment::Var(name) => {
                    let value = env.var(name).filter(|v| !v.is_empty())?;
                    out.push_str(&glob::Pattern::escape(&value));
                }
            }
        }
        Some(out.replace('\\', "/"))
    }

    /// Expands the pattern and returns the paths that exist right now,
    /// sorted. Wildcards are matched case-insensitively.
    pub fn resolve(&self, env: &dyn Environment) -> Vec<PathBuf> {
        let Some(pattern) = self.expand(env) else {
            return Vec::new();
        };
        let options = MatchOptions {
            case_sensitive: false,
            require_literal_separator: true,
            require_literal_leading_dot: false,
        };
        let Ok(paths) = glob::glob_with(&pattern, options) else {
            return Vec::new();
        };
        let mut found: Vec<PathBuf> = paths.filter_map(Result::ok).collect();
        found.sort();
        found.dedup();
        found
    }
}

impl std::fmt::Display for PathPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.raw)
    }
}

/// `C:`, `C:/...` or `\\server\...`.
fn is_absolute_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let drive_ok = drive && (bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\'));
    drive_ok || text.starts_with("\\\\") || text.starts_with("//")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::tests::FakeEnv;

    #[test]
    fn expands_variables_case_insensitively() {
        let env = FakeEnv::new().var("LOCALAPPDATA", r"C:\Users\me\AppData\Local");
        let pattern = PathPattern::parse("%localappdata%/npm-cache").unwrap();
        assert_eq!(
            pattern.expand(&env).unwrap(),
            "C:/Users/me/AppData/Local/npm-cache"
        );
    }

    #[test]
    fn expands_several_variables_and_backslashes() {
        let env = FakeEnv::new()
            .var("SYSTEMDRIVE", "C:")
            .var("USERNAME", "me");
        let pattern = PathPattern::parse(r"%SYSTEMDRIVE%\Users\%USERNAME%\Downloads").unwrap();
        assert_eq!(pattern.expand(&env).unwrap(), "C:/Users/me/Downloads");
    }

    #[test]
    fn missing_or_empty_variable_means_no_path() {
        let env = FakeEnv::new().var("EMPTY", "");
        assert_eq!(PathPattern::parse("%NOPE%/x").unwrap().expand(&env), None);
        assert_eq!(PathPattern::parse("%EMPTY%/x").unwrap().expand(&env), None);
        assert!(PathPattern::parse("%NOPE%/x")
            .unwrap()
            .resolve(&env)
            .is_empty());
    }

    #[test]
    fn wildcards_in_variable_values_are_literal() {
        let env = FakeEnv::new().var("ODD", "C:/a[1]*");
        let pattern = PathPattern::parse("%ODD%/*").unwrap();
        assert_eq!(pattern.expand(&env).unwrap(), "C:/a[[]1[]][*]/*");
    }

    #[test]
    fn rejects_bad_patterns() {
        for bad in [
            "",
            " C:/x",
            "relative/path",
            "%TEMP",
            "C:/%%/x",
            "%NOT VALID%/x",
            "%TEMP%/../Windows",
            r"C:\Users\..\Windows",
            "C:relative",
            "/usr/x",
        ] {
            assert!(PathPattern::parse(bad).is_err(), "accepted `{bad}`");
        }
    }

    #[test]
    fn accepts_good_patterns() {
        for good in [
            "C:",
            "C:/Windows/Temp",
            r"C:\Windows\Temp",
            r"\\server\share",
            "%TEMP%",
            "%ProgramFiles(x86)%/Foo",
            "%USERPROFILE%/*/cache",
        ] {
            assert!(PathPattern::parse(good).is_ok(), "rejected `{good}`");
        }
    }

    #[test]
    fn resolves_wildcards_against_the_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for p in ["a/cache", "b/cache", "b/other", "c/cache", "d"] {
            std::fs::create_dir_all(root.join(p)).unwrap();
        }
        std::fs::write(root.join("e.log"), b"x").unwrap();
        std::fs::write(root.join("f.txt"), b"x").unwrap();

        let env = FakeEnv::new().var("ROOT", root.to_str().unwrap());

        let found = PathPattern::parse("%ROOT%/*/cache").unwrap().resolve(&env);
        let names: Vec<_> = found
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            names,
            vec![
                PathBuf::from("a/cache"),
                PathBuf::from("b/cache"),
                PathBuf::from("c/cache"),
            ]
        );

        let logs = PathPattern::parse("%ROOT%/*.log").unwrap().resolve(&env);
        assert_eq!(logs, vec![root.join("e.log")]);

        let one = PathPattern::parse("%ROOT%/?").unwrap().resolve(&env);
        assert_eq!(one.len(), 4);

        let deep = PathPattern::parse("%ROOT%/**/other").unwrap().resolve(&env);
        assert_eq!(deep, vec![root.join("b").join("other")]);

        let plain = PathPattern::parse("%ROOT%/d").unwrap();
        assert!(!plain.has_wildcards());
        assert_eq!(plain.resolve(&env), vec![root.join("d")]);

        assert!(PathPattern::parse("%ROOT%/missing")
            .unwrap()
            .resolve(&env)
            .is_empty());
    }
}
