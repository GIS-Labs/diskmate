//! Checks the rule files shipped in the repository's `rules/` directory.

use std::path::PathBuf;

use diskmate_rules::{load_dir, Action, Environment, RegistryKey, Risk, SystemEnvironment};

const GROUPS: [&str; 5] = ["system", "browser", "chat", "personal", "dev"];

fn rules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules")
}

#[test]
fn bundled_rules_load_without_errors() {
    let report = load_dir(&rules_dir());
    assert!(report.errors.is_empty(), "{:#?}", report.errors);
    assert!(
        report.rules.len() >= 30,
        "only {} rules",
        report.rules.len()
    );

    for rule in report.rules.rules() {
        assert!(
            GROUPS.contains(&rule.group.as_str()),
            "{}: unexpected group `{}`",
            rule.origin,
            rule.group
        );
        // A rule that only migrates must say so, and vice versa.
        assert_eq!(
            rule.risk == Risk::Migrate,
            rule.action == Action::Migrate,
            "{}: risk `migrate` and action `migrate` go together",
            rule.origin
        );
        if rule.risk == Risk::Forbidden {
            assert!(
                rule.id.starts_with("forbidden-"),
                "{}: forbidden rule ids start with `forbidden-`",
                rule.origin
            );
        }
    }
}

/// An environment where only `%USERPROFILE%` is set.
struct Profile(String);

impl Environment for Profile {
    fn var(&self, name: &str) -> Option<String> {
        (name == "USERPROFILE").then(|| self.0.clone())
    }

    fn registry_key_exists(&self, _key: &RegistryKey) -> bool {
        false
    }
}

#[test]
fn node_modules_rule_keeps_only_the_outer_folder() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for p in [
        "source/app/node_modules/react/node_modules/x",
        "source/app/src",
        "repos/group/lib/node_modules/.bin",
        "Desktop/demo/node_modules",
        "Documents/other/node_modules",
    ] {
        std::fs::create_dir_all(home.join(p)).unwrap();
    }

    let report = load_dir(&rules_dir());
    let resolved = report
        .rules
        .resolve(&Profile(home.to_str().unwrap().to_string()));
    let rule = resolved
        .rules()
        .iter()
        .find(|r| r.rule.id == "node-modules")
        .unwrap();
    assert_eq!(
        rule.paths,
        vec![
            home.join("Desktop/demo/node_modules"),
            home.join("repos/group/lib/node_modules"),
            home.join("source/app/node_modules"),
        ]
    );
}

/// Resolves every rule on this machine and prints what it matched, to check
/// the paths by hand: `cargo test -p diskmate-rules --test bundled_rules --
/// --ignored --nocapture`. Also checks that no path of a normal rule is
/// protected by a forbidden rule.
#[test]
#[ignore = "inspects the real machine; run by hand"]
fn report_matches_on_this_machine() {
    let report = load_dir(&rules_dir());
    let resolved = report.rules.resolve(&SystemEnvironment);
    for rule in report.rules.rules() {
        match resolved.rules().iter().find(|r| r.rule.id == rule.id) {
            None => println!("{:<36} hidden (detect failed)", rule.id),
            Some(r) if r.paths.is_empty() => println!("{:<36} no paths", rule.id),
            Some(r) => {
                println!("{:<36} {} path(s)", rule.id, r.paths.len());
                for path in r.paths.iter().take(5) {
                    println!("    {}", path.display());
                }
                if rule.risk != Risk::Forbidden {
                    for path in &r.paths {
                        assert_eq!(
                            resolved.forbidden_by(path),
                            None,
                            "{}: {} is protected",
                            rule.id,
                            path.display()
                        );
                    }
                }
            }
        }
    }
    println!(
        "{} of {} rules shown",
        resolved.rules().len(),
        report.rules.len()
    );
}
