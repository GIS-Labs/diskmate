//! Integration tests. Everything happens inside temporary directories; items
//! sent to the recycle bin are purged again at the end of each test.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use diskmate_actions::{
    run_command, ActionError, CommandPlan, CommandStatus, CompactPlan, DeleteMode, DeletePlan,
    MigratePlan, MigrateRequest, NoForbiddenRules, Size,
};
use diskmate_rules::{parse_rule, RuleSet, SystemEnvironment};

/// A name no other test (or earlier run) uses, so recycle bin entries can
/// be found and purged.
fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("dmt-{tag}-{}-{nanos}", std::process::id())
}

/// Removes every recycle bin entry whose name starts with `prefix`.
fn purge_recycle_bin(prefix: &str) {
    let items: Vec<_> = trash::os_limited::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| item.name.to_string_lossy().starts_with(prefix))
        .collect();
    if !items.is_empty() {
        let _ = trash::os_limited::purge_all(items);
    }
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

/// A tree of 3 files, 600 bytes.
fn make_tree(root: &Path) -> Size {
    write(&root.join("a.bin"), 100);
    write(&root.join("sub/b.bin"), 200);
    write(&root.join("sub/deeper/c.bin"), 300);
    fs::create_dir_all(root.join("empty")).unwrap();
    Size {
        files: 3,
        bytes: 600,
    }
}

/// Opens a file so that nobody else can read, move or delete it.
#[cfg(windows)]
fn lock(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

/// The resolved rule set with one forbidden rule covering `path`.
fn forbidding(path: &Path) -> diskmate_rules::Resolved {
    let text = format!(
        r#"
[rule]
id = "test-forbidden"
group = "system"
risk = "forbidden"
paths = ['{}']
[rule.name]
zh = "禁区"
en = "forbidden"
[rule.explain]
zh = "测试"
en = "test"
"#,
        path.display()
    );
    let rule = parse_rule(&text, "test").unwrap();
    RuleSet::new(vec![rule])
        .unwrap()
        .resolve(&SystemEnvironment)
}

// ---------------------------------------------------------------- delete

#[test]
fn delete_moves_to_the_recycle_bin() {
    let dir = tempfile::tempdir().unwrap();
    let name = unique("recycle");
    let target = dir.path().join(&name);
    let size = make_tree(&target);

    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    assert_eq!(plan.preview().total, size);
    assert_eq!(plan.preview().frees, Some(600));
    assert!(target.exists(), "planning must not touch anything");

    let report = plan
        .execute(DeleteMode::RecycleBin, &NoForbiddenRules)
        .unwrap();
    purge_recycle_bin(&name);

    assert!(!target.exists());
    assert_eq!(report.recycled, vec![target]);
    assert_eq!(report.freed, 600);
    assert!(report.skipped_in_use.is_empty());
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

#[cfg(windows)]
#[test]
fn recycle_skips_files_in_use() {
    // Every name is unique: the contents end up in the recycle bin one by
    // one and are purged by prefix.
    let dir = tempfile::tempdir().unwrap();
    let name = unique("in-use");
    let target = dir.path().join(&name);
    let free = target.join(format!("{name}-free.bin"));
    let sub = target.join(format!("{name}-sub"));
    let busy = sub.join(format!("{name}-busy.bin"));
    let deeper = sub.join(format!("{name}-deeper"));
    write(&free, 100);
    write(&busy, 200);
    write(&deeper.join(format!("{name}-c.bin")), 300);
    let handle = lock(&busy);

    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    let report = plan
        .execute(DeleteMode::RecycleBin, &NoForbiddenRules)
        .unwrap();
    drop(handle);
    purge_recycle_bin(&name);

    assert_eq!(report.skipped_in_use, vec![busy.clone()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.freed, 400);
    assert!(busy.exists());
    assert!(!free.exists());
    assert!(!deeper.exists());
    assert!(report.recycled.contains(&free));
    assert!(report.recycled.contains(&deeper));
}

#[cfg(windows)]
#[test]
fn recycle_reports_paths_too_long_instead_of_hanging() {
    // The shell can hang on a hidden prompt when asked to recycle a folder
    // that holds paths of 260+ characters.
    let dir = tempfile::tempdir().unwrap();
    let name = unique("long");
    let target = dir.path().join(&name);
    let short = target.join(format!("{name}-short.bin"));
    write(&short, 100);
    let mut deep = target.clone();
    while deep.as_os_str().len() < 300 {
        deep = deep.join("a-rather-long-folder-name-0123456789");
    }
    let deep_file = deep.join("deep.bin");
    write(&deep_file, 50);

    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    let report = plan
        .execute(DeleteMode::RecycleBin, &NoForbiddenRules)
        .unwrap();
    purge_recycle_bin(&name);

    assert_eq!(report.recycled, vec![short.clone()]);
    assert!(!short.exists());
    assert!(deep_file.exists());
    assert_eq!(report.freed, 100);
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    assert!(report.failed[0].1.contains("too long"));
    assert!(deep_file.starts_with(&report.failed[0].0));

    // Permanent deletion handles long paths.
    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    plan.execute(
        DeleteMode::Permanent(plan.confirm_permanent()),
        &NoForbiddenRules,
    )
    .unwrap();
    assert!(!target.exists());
}

#[test]
fn permanent_delete_needs_this_plans_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cache");
    make_tree(&target);
    let other = DeletePlan::new(vec![dir.path().join("other")], &NoForbiddenRules).unwrap();
    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();

    let wrong = DeleteMode::Permanent(other.confirm_permanent());
    assert!(matches!(
        plan.execute(wrong, &NoForbiddenRules),
        Err(ActionError::NotConfirmed)
    ));
    assert!(target.join("sub/deeper/c.bin").exists());

    let right = DeleteMode::Permanent(plan.confirm_permanent());
    let report = plan.execute(right, &NoForbiddenRules).unwrap();
    assert!(!target.exists());
    assert_eq!(report.freed, 600);
    assert!(report.recycled.is_empty());
}

#[cfg(windows)]
#[test]
fn permanent_delete_skips_files_in_use() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cache");
    make_tree(&target);
    let busy = target.join("sub/deeper/c.bin");
    let handle = lock(&busy);

    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    let report = plan
        .execute(
            DeleteMode::Permanent(plan.confirm_permanent()),
            &NoForbiddenRules,
        )
        .unwrap();
    drop(handle);

    assert_eq!(report.skipped_in_use, vec![busy.clone()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.freed, 300);
    assert!(busy.exists());
    assert!(!target.join("a.bin").exists());
    assert!(!target.join("empty").exists());
}

#[test]
fn delete_does_not_follow_links() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    make_tree(&outside);
    let target = dir.path().join("cache");
    fs::create_dir_all(&target).unwrap();
    let link = target.join("link");
    #[cfg(windows)]
    junction::create(&outside, &link).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    let plan = DeletePlan::new(vec![target.clone()], &NoForbiddenRules).unwrap();
    assert_eq!(plan.preview().total, Size::default());
    plan.execute(
        DeleteMode::Permanent(plan.confirm_permanent()),
        &NoForbiddenRules,
    )
    .unwrap();
    assert!(!target.exists());
    assert_eq!(fs::read(outside.join("a.bin")).unwrap().len(), 100);
}

#[test]
fn missing_paths_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let plan = DeletePlan::new(vec![gone.clone()], &NoForbiddenRules).unwrap();
    assert!(!plan.preview().paths[0].exists);
    let report = plan
        .execute(DeleteMode::RecycleBin, &NoForbiddenRules)
        .unwrap();
    assert_eq!(report.missing, vec![gone]);
    assert_eq!(report.freed, 0);
}

// ------------------------------------------------------------- forbidden

#[test]
fn forbidden_paths_are_refused_by_every_action() {
    let dir = tempfile::tempdir().unwrap();
    let protected = dir.path().join("System32");
    make_tree(&protected);
    let disk = protected.join("disk.vhdx");
    write(&disk, 10);
    let guard = forbidding(&protected);
    let forbidden = |r: Result<(), ActionError>| {
        assert!(
            matches!(&r, Err(ActionError::Forbidden { rule, .. }) if rule == "test-forbidden"),
            "{r:?}"
        );
    };

    // The path itself, something inside it, and a parent that contains it.
    for path in [
        protected.clone(),
        protected.join("sub"),
        dir.path().to_path_buf(),
    ] {
        forbidden(DeletePlan::new(vec![path.clone()], &guard).map(drop));
        forbidden(CommandPlan::new("echo hi", None, vec![path.clone()], &guard).map(drop));
        forbidden(
            MigratePlan::new(
                MigrateRequest::new(&path, dir.path().join("..moved")),
                &guard,
            )
            .map(drop),
        );
    }
    forbidden(CompactPlan::new(&disk, &guard).map(drop));
    forbidden(
        MigratePlan::new(
            MigrateRequest::new(dir.path().join("x"), protected.join("into")),
            &guard,
        )
        .map(drop),
    );

    // A plan made before the rule existed is refused when executed.
    let plan = DeletePlan::new(vec![protected.join("sub")], &NoForbiddenRules).unwrap();
    forbidden(plan.execute(DeleteMode::RecycleBin, &guard).map(drop));
    assert!(protected.join("sub/b.bin").exists());
}

// --------------------------------------------------------------- migrate

/// Source and destination in two separate temporary directories.
fn migration() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PathBuf) {
    let from = tempfile::tempdir().unwrap();
    let to = tempfile::tempdir().unwrap();
    let source = from.path().join("WeChat Files");
    let destination = to.path().join("diskmate").join("WeChat Files");
    make_tree(&source);
    (from, to, source, destination)
}

fn request(source: &Path, destination: &Path) -> MigrateRequest {
    let mut req = MigrateRequest::new(source, destination);
    req.reserve = 0;
    req
}

#[test]
fn migrate_copies_verifies_and_leaves_a_junction() {
    let (_from, _to, source, destination) = migration();
    let plan = MigratePlan::new(request(&source, &destination), &NoForbiddenRules).unwrap();
    assert_eq!(
        plan.preview().total,
        Size {
            files: 3,
            bytes: 600
        }
    );
    assert!(plan.running().is_empty());
    assert!(plan.available() >= plan.needed());

    let report = plan.execute(&NoForbiddenRules).unwrap();
    assert_eq!(
        report.copied,
        Size {
            files: 3,
            bytes: 600
        }
    );
    assert_eq!(report.leftover, None);

    // The old path is now a link; the files are reachable through it.
    let meta = fs::symlink_metadata(&source).unwrap();
    assert!(meta.file_type().is_symlink());
    assert_eq!(
        fs::read(source.join("sub/deeper/c.bin")).unwrap().len(),
        300
    );
    assert_eq!(fs::read(destination.join("a.bin")).unwrap().len(), 100);
    assert!(destination.join("empty").is_dir());
    #[cfg(windows)]
    assert_eq!(
        junction::get_target(&source).unwrap(),
        destination,
        "junction points at the copy"
    );
    // No renamed source is left next to it.
    let siblings: Vec<_> = fs::read_dir(source.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(siblings.len(), 1, "{siblings:?}");

    // Migrating again is refused: the source is a link now.
    let again = MigratePlan::new(
        request(&source, &destination.with_file_name("again")),
        &NoForbiddenRules,
    );
    assert!(matches!(again, Err(ActionError::Invalid(_))));
}

#[test]
fn migrate_without_enough_space_leaves_everything_in_place() {
    let (_from, _to, source, destination) = migration();
    let mut req = request(&source, &destination);
    req.reserve = u64::MAX / 2;
    let plan = MigratePlan::new(req, &NoForbiddenRules).unwrap();
    assert!(plan.available() < plan.needed());

    let err = plan.execute(&NoForbiddenRules).unwrap_err();
    assert!(matches!(err, ActionError::NotEnoughSpace { .. }), "{err:?}");
    assert!(!fs::symlink_metadata(&source)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(crate_size(&source), (3, 600));
    assert!(!destination.exists());
}

#[cfg(windows)]
#[test]
fn migrate_failing_halfway_keeps_the_source_intact() {
    let (_from, _to, source, destination) = migration();
    // c.bin is copied last-ish; whatever was copied before it must be
    // cleaned up again.
    let handle = lock(&source.join("sub/deeper/c.bin"));
    let plan = MigratePlan::new(request(&source, &destination), &NoForbiddenRules).unwrap();
    let err = plan.execute(&NoForbiddenRules).unwrap_err();
    drop(handle);

    assert!(matches!(err, ActionError::InUse { .. }), "{err:?}");
    assert!(!destination.exists(), "partial copy must be removed");
    assert!(!fs::symlink_metadata(&source)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(crate_size(&source), (3, 600));
}

#[cfg(windows)]
#[test]
fn migrate_refuses_when_the_source_is_held_open() {
    // A file that can still be read (so the copy succeeds) but whose folder
    // cannot be renamed while it is open.
    let (_from, _to, source, destination) = migration();
    let handle = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(source.join("a.bin"))
            .unwrap()
    };
    let plan = MigratePlan::new(request(&source, &destination), &NoForbiddenRules).unwrap();
    let err = plan.execute(&NoForbiddenRules).unwrap_err();
    drop(handle);

    assert!(matches!(err, ActionError::InUse { .. }), "{err:?}");
    assert!(!destination.exists());
    assert_eq!(crate_size(&source), (3, 600));
}

#[test]
fn migrate_refuses_while_the_program_runs() {
    let (_from, _to, source, destination) = migration();
    let me = std::env::current_exe().unwrap();
    let me = me.file_name().unwrap().to_str().unwrap().to_string();
    let req = request(&source, &destination).processes([me.clone(), "not-running.exe".into()]);
    let plan = MigratePlan::new(req, &NoForbiddenRules).unwrap();
    assert_eq!(plan.running(), std::slice::from_ref(&me));

    let err = plan.execute(&NoForbiddenRules).unwrap_err();
    assert!(
        matches!(&err, ActionError::ProcessesRunning(names) if names == &[me]),
        "{err:?}"
    );
    assert!(!destination.exists());
}

#[test]
fn migrate_checks_the_destination() {
    let (_from, to, source, destination) = migration();
    // Not empty.
    write(&destination.join("x"), 1);
    assert!(matches!(
        MigratePlan::new(request(&source, &destination), &NoForbiddenRules),
        Err(ActionError::Invalid(_))
    ));
    // Inside the source.
    assert!(matches!(
        MigratePlan::new(request(&source, &source.join("SUB2")), &NoForbiddenRules),
        Err(ActionError::Invalid(_))
    ));
    // Not on a local drive.
    #[cfg(windows)]
    assert!(matches!(
        MigratePlan::new(
            request(&source, Path::new(r"\\server\share\moved")),
            &NoForbiddenRules
        ),
        Err(ActionError::Invalid(_))
    ));
    // An empty existing folder is fine and gets replaced by the copy.
    let empty = to.path().join("empty-target");
    fs::create_dir_all(&empty).unwrap();
    let report = MigratePlan::new(request(&source, &empty), &NoForbiddenRules)
        .unwrap()
        .execute(&NoForbiddenRules)
        .unwrap();
    assert_eq!(report.copied.files, 3);
    assert_eq!(fs::read(empty.join("a.bin")).unwrap().len(), 100);
}

fn crate_size(path: &Path) -> (u64, u64) {
    fn walk(p: &Path, acc: &mut (u64, u64)) {
        for e in fs::read_dir(p).unwrap() {
            let e = e.unwrap();
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                walk(&e.path(), acc);
            } else {
                acc.0 += 1;
                acc.1 += meta.len();
            }
        }
    }
    let mut acc = (0, 0);
    walk(path, &mut acc);
    acc
}

// --------------------------------------------------------------- command

#[test]
fn command_output_and_exit_code_are_collected() {
    let out = run_command(
        "echo hello&& echo oops 1>&2&& exit 3",
        Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(out.status, CommandStatus::Exited(3));
    assert!(!out.success());
    assert!(out.stdout.contains("hello"), "{out:?}");
    assert!(out.stderr.contains("oops"), "{out:?}");

    let ok = run_command("echo done", Duration::from_secs(30)).unwrap();
    assert!(ok.success());
}

#[cfg(windows)]
#[test]
fn command_is_killed_after_the_timeout() {
    let out = run_command("ping -n 30 127.0.0.1", Duration::from_millis(500)).unwrap();
    assert_eq!(out.status, CommandStatus::TimedOut);
    assert!(out.duration < Duration::from_secs(10), "{:?}", out.duration);
}

#[cfg(windows)]
#[test]
fn command_plan_measures_what_it_freed() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    make_tree(&cache);
    let plan = CommandPlan::new(
        format!("del /q \"{}\"", cache.join("a.bin").display()),
        Some(Duration::from_secs(30)),
        vec![cache.clone()],
        &NoForbiddenRules,
    )
    .unwrap();
    assert_eq!(plan.preview().frees, Some(600));
    let report = plan.execute(&NoForbiddenRules).unwrap();
    assert!(report.output.success(), "{:?}", report.output);
    assert_eq!(report.freed, 100);
    assert!(!cache.join("a.bin").exists());
}

#[test]
fn empty_command_is_rejected() {
    assert!(matches!(
        CommandPlan::new("  ", None, vec![], &NoForbiddenRules),
        Err(ActionError::Invalid(_))
    ));
}
