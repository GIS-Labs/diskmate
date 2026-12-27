//! The rules shipped with diskmate, compiled into every program that uses
//! this crate (the app and the elevated helper read the same rules).

use crate::{parse_rule, RuleSet};

/// Rule files compiled in: `(path below rules/, contents)`.
const BUNDLED_RULES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/bundled_rules.rs"));

/// Loads the rules shipped with the program. Broken rules are skipped and
/// reported as messages.
pub fn bundled_rules() -> (RuleSet, Vec<String>) {
    let mut set = RuleSet::default();
    let mut errors = Vec::new();
    for (name, text) in BUNDLED_RULES {
        let origin = format!("rules/{name}");
        if let Err(err) = parse_rule(text, &origin).and_then(|rule| set.insert(rule)) {
            errors.push(err.to_string());
        }
    }
    (set, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_rules_all_load() {
        let (set, errors) = bundled_rules();
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(set.get("windows-temp").is_some());
    }
}
