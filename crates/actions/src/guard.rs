//! Refusing forbidden paths.

use std::path::{Component, Path};

use crate::{ActionError, Result};

/// Tells actions which paths are protected. Implemented by
/// [`diskmate_rules::Resolved`], which knows the forbidden rules.
pub trait Guard {
    /// Id of the forbidden rule that protects `path` (because it is, lies
    /// inside or contains a forbidden path), or `None`.
    fn forbidden_by(&self, path: &Path) -> Option<String>;
}

impl Guard for diskmate_rules::Resolved {
    fn forbidden_by(&self, path: &Path) -> Option<String> {
        diskmate_rules::Resolved::forbidden_by(self, path).map(str::to_string)
    }
}

/// A guard without forbidden rules: only the built-in checks apply (no
/// relative paths, no `..`, no drive or share roots). Meant for tests and
/// tools; the app always passes the resolved rule set.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoForbiddenRules;

impl Guard for NoForbiddenRules {
    fn forbidden_by(&self, _path: &Path) -> Option<String> {
        None
    }
}

/// Fails unless `path` may be touched.
pub(crate) fn check(guard: &dyn Guard, path: &Path) -> Result<()> {
    let unsafe_path = |reason| ActionError::UnsafePath {
        path: path.to_path_buf(),
        reason,
    };
    if !path.is_absolute() {
        return Err(unsafe_path("not an absolute path"));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path("contains `..`"));
    }
    if !path.components().any(|c| matches!(c, Component::Normal(_))) {
        return Err(unsafe_path("is a drive or share root"));
    }
    if let Some(rule) = guard.forbidden_by(path) {
        return Err(ActionError::Forbidden {
            path: path.to_path_buf(),
            rule,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Below(PathBuf);

    impl Guard for Below {
        fn forbidden_by(&self, path: &Path) -> Option<String> {
            path.starts_with(&self.0).then(|| "rule".to_string())
        }
    }

    fn root() -> PathBuf {
        std::env::temp_dir()
            .components()
            .take_while(|c| !matches!(c, Component::Normal(_)))
            .collect()
    }

    #[test]
    fn built_in_checks() {
        let g = NoForbiddenRules;
        let tmp = std::env::temp_dir();
        for bad in [
            PathBuf::from("relative/dir"),
            root(),
            tmp.join("a").join("..").join("b"),
        ] {
            assert!(
                matches!(check(&g, &bad), Err(ActionError::UnsafePath { .. })),
                "{bad:?}"
            );
        }
        assert!(check(&g, &tmp.join("a")).is_ok());
    }

    #[test]
    fn forbidden_rule_refuses() {
        let tmp = std::env::temp_dir();
        let guard = Below(tmp.join("x"));
        assert!(matches!(
            check(&guard, &tmp.join("x").join("y")),
            Err(ActionError::Forbidden { rule, .. }) if rule == "rule"
        ));
        assert!(check(&guard, &tmp.join("z")).is_ok());
    }
}
