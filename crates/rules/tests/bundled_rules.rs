//! Checks the rule files shipped in the repository's `rules/` directory.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use diskmate_rules::{
    load_dir, Action, Environment, Estimate, RegistryKey, Risk, SystemEnvironment,
};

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
        // Compacting a virtual disk frees only its free space, which is not
        // known before; the size of the disk file must never count.
        if rule.action == Action::CompactVdisk {
            assert_eq!(
                rule.estimate,
                Estimate::AfterAction,
                "{}: compact-vdisk needs estimate = \"after-action\"",
                rule.origin
            );
        }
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
fn winsxs_is_estimated_by_dism() {
    let report = load_dir(&rules_dir());
    let winsxs = report.rules.get("winsxs").unwrap();
    assert_eq!(winsxs.estimate, Estimate::ComponentStore);
    // DISM runs as administrator: by full path, never looked up in the
    // current directory or on PATH.
    let Action::Command { run, .. } = &winsxs.action else {
        panic!("winsxs runs a command");
    };
    assert!(run.starts_with(r"%SystemRoot%\System32\Dism.exe "), "{run}");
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

/// Creates `path` with `len` bytes (sparse where the file system allows) and
/// a modification time `days_ago` days in the past.
fn make_file(path: &Path, len: u64, days_ago: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    file.set_len(len).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(days_ago * 24 * 60 * 60))
        .unwrap();
}

/// Paths matched by the bundled rule `id` below `home`, relative to it.
fn matched(home: &Path, id: &str) -> Vec<PathBuf> {
    let report = load_dir(&rules_dir());
    let resolved = report
        .rules
        .resolve(&Profile(home.to_str().unwrap().to_string()));
    let rule = resolved.rules().iter().find(|r| r.rule.id == id).unwrap();
    rule.paths
        .iter()
        .map(|p| p.strip_prefix(home).unwrap().to_path_buf())
        .collect()
}

#[test]
fn user_large_files_rule_lists_files_of_1_gb_and_more() {
    const GB: u64 = 1 << 30;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    make_file(&home.join("Videos/movie.mkv"), GB, 0);
    make_file(&home.join("Documents/backup/disk.img"), 2 * GB, 400);
    make_file(&home.join("Desktop/almost.iso"), GB - 1, 400);
    make_file(&home.join("Music/song.flac"), 50 << 20, 400);
    // Outside the personal folders the rule looks at.
    make_file(&home.join("AppData/Local/Docker/disk.vhdx"), 2 * GB, 400);
    make_file(&home.join("Downloads/big.iso"), 2 * GB, 400);

    assert_eq!(
        matched(home, "user-large-files"),
        vec![
            PathBuf::from("Documents/backup/disk.img"),
            PathBuf::from("Videos/movie.mkv"),
        ]
    );
}

#[test]
fn downloads_rule_lists_large_old_files_only() {
    const MB: u64 = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    make_file(&home.join("Downloads/old-setup.exe"), 100 * MB, 30);
    make_file(&home.join("Downloads/videos/old.mp4"), 900 * MB, 200);
    make_file(&home.join("Downloads/new-setup.exe"), 500 * MB, 29);
    make_file(&home.join("Downloads/old-small.pdf"), 100 * MB - 1, 365);
    make_file(&home.join("Documents/old-big.zip"), 500 * MB, 365);

    assert_eq!(
        matched(home, "downloads-large-old"),
        vec![
            PathBuf::from("Downloads/old-setup.exe"),
            PathBuf::from("Downloads/videos/old.mp4"),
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
