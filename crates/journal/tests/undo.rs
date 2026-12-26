//! Integration tests: run actions through the journal and undo them.
//! Everything happens inside temporary directories; items sent to the
//! recycle bin are purged again at the end of each test.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use diskmate_actions::{DeleteMode, DeletePlan, MigratePlan, MigrateRequest, NoForbiddenRules};
use diskmate_journal::{Action, Journal, JournalError, Status, Undo};

/// A name no other test (or earlier run) uses, so recycle bin entries can
/// be found and purged.
fn unique(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("dmj-{tag}-{}-{nanos}", std::process::id())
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

/// Builds a small tree (no file extensions: older `trash` versions name
/// restored items after Explorer's display name).
fn make_tree(root: &Path) {
    for (rel, bytes) in [
        ("a", 100usize),
        ("sub/b", 200),
        ("sub/deeper/c", 300),
        ("sub/deeper/d", 0),
    ] {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let content: Vec<u8> = (0..bytes).map(|i| (i % 251) as u8).collect();
        fs::write(path, content).unwrap();
    }
    fs::create_dir_all(root.join("empty")).unwrap();
}

/// Relative path → file contents (`None` for folders), for comparing
/// trees before and after.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(!meta.file_type().is_symlink(), "unexpected link {rel:?}");
            if meta.is_dir() {
                out.insert(rel, None);
                walk(root, &path, out);
            } else {
                out.insert(rel, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn open_journal(dir: &Path) -> Journal {
    Journal::open(dir.join("journal")).unwrap()
}

#[test]
fn recycle_then_undo_restores_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let name = unique("recycle");
    let data = dir.path().join("data");
    let folder = data.join(&name);
    make_tree(&folder);
    let file = data.join(format!("{name}-file"));
    fs::write(&file, b"loose file").unwrap();
    let before = snapshot(&data);

    let guard = NoForbiddenRules;
    let plan = DeletePlan::new(vec![folder.clone(), file.clone()], &guard).unwrap();
    let (id, report) = journal
        .run_delete(Some("test-rule"), &plan, DeleteMode::RecycleBin, &guard)
        .unwrap();
    assert!(!folder.exists() && !file.exists());
    assert_eq!(report.recycled.len(), 2);

    let entry = journal.get(&id).unwrap();
    assert_eq!(entry.status, Status::Succeeded);
    assert_eq!(entry.action, Action::Recycle);
    assert_eq!(entry.rule.as_deref(), Some("test-rule"));
    assert_eq!(entry.paths, vec![folder.clone(), file.clone()]);
    assert_eq!(entry.size, 600 + 10);
    assert_eq!(entry.details.freed, 610);
    assert!(entry.can_undo());

    // Shown when the test fails: how the recycle bin spells the paths.
    for item in trash::os_limited::list().unwrap_or_default() {
        if item.name.to_string_lossy().starts_with(&name) {
            eprintln!("recycle bin: {}", item.original_path().display());
        }
    }
    eprintln!("recorded: {:?}", entry.details.recycled);
    let undone = journal.undo(&id, &guard).unwrap();
    purge_recycle_bin(&name);
    assert_eq!(undone.undo_error, None);
    assert!(
        matches!(undone.undo, Undo::Done { .. }),
        "{:?}",
        undone.undo
    );
    assert_eq!(snapshot(&data), before);

    // Stored, and a second undo is refused.
    assert!(matches!(journal.get(&id).unwrap().undo, Undo::Done { .. }));
    assert!(matches!(
        journal.undo(&id, &guard),
        Err(JournalError::CannotUndo { .. })
    ));
}

#[test]
fn recycle_undo_does_not_overwrite_a_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let name = unique("occupied");
    let file = dir.path().join(&name);
    fs::write(&file, b"old").unwrap();

    let guard = NoForbiddenRules;
    let plan = DeletePlan::new(vec![file.clone()], &guard).unwrap();
    let (id, _) = journal
        .run_delete(None, &plan, DeleteMode::RecycleBin, &guard)
        .unwrap();
    fs::write(&file, b"new").unwrap();

    let entry = journal.undo(&id, &guard).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"new");
    assert!(entry.undo_error.as_deref().unwrap().contains("exists"));
    // Still undoable once the new file is out of the way.
    assert_eq!(entry.undo, Undo::Available);
    fs::remove_file(&file).unwrap();
    let entry = journal.undo(&id, &guard).unwrap();
    purge_recycle_bin(&name);
    assert!(matches!(entry.undo, Undo::Done { .. }), "{entry:?}");
    assert_eq!(fs::read(&file).unwrap(), b"old");
}

#[test]
fn permanent_deletion_is_recorded_as_not_undoable() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let folder = dir.path().join("gone");
    make_tree(&folder);

    let guard = NoForbiddenRules;
    let plan = DeletePlan::new(vec![folder.clone()], &guard).unwrap();
    let mode = DeleteMode::Permanent(plan.confirm_permanent());
    let (id, _) = journal.run_delete(None, &plan, mode, &guard).unwrap();
    assert!(!folder.exists());

    let entry = journal.get(&id).unwrap();
    assert_eq!(entry.action, Action::DeletePermanently);
    assert!(!entry.can_undo());
    assert!(matches!(entry.undo, Undo::Unavailable { .. }));
}

#[test]
fn migrate_then_undo_moves_the_files_back() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let source = dir.path().join("c-drive/WeChat Files");
    make_tree(&source);
    let destination = dir.path().join("d-drive/diskmate/WeChat Files");
    let before = snapshot(&source);

    let guard = NoForbiddenRules;
    let mut request = MigrateRequest::new(&source, &destination);
    request.reserve = 0;
    let plan = MigratePlan::new(request, &guard).unwrap();
    let (id, report) = journal.run_migrate(Some("wechat"), &plan, &guard).unwrap();
    assert_eq!(report.leftover, None);
    assert!(fs::symlink_metadata(&source)
        .unwrap()
        .file_type()
        .is_symlink());

    let entry = journal.get(&id).unwrap();
    assert_eq!(entry.paths, vec![source.clone()]);
    assert!(matches!(&entry.action, Action::Migrate { destination: d, .. } if d == &destination));
    assert_eq!(entry.details.freed, 600);
    assert!(entry.can_undo());

    let undone = journal.undo(&id, &guard).unwrap();
    assert_eq!(undone.undo_error, None);
    assert!(
        matches!(undone.undo, Undo::Done { .. }),
        "{:?}",
        undone.undo
    );
    assert!(!destination.exists());
    let meta = fs::symlink_metadata(&source).unwrap();
    assert!(meta.is_dir() && !meta.file_type().is_symlink());
    assert_eq!(snapshot(&source), before);
}

#[test]
fn migrate_undo_refuses_when_the_junction_was_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let source = dir.path().join("src");
    make_tree(&source);
    let destination = dir.path().join("dst");

    let guard = NoForbiddenRules;
    let mut request = MigrateRequest::new(&source, &destination);
    request.reserve = 0;
    let plan = MigratePlan::new(request, &guard).unwrap();
    let (id, _) = journal.run_migrate(None, &plan, &guard).unwrap();

    // The user removed the junction and put a real folder there.
    fs::remove_dir(&source).unwrap();
    fs::create_dir(&source).unwrap();
    fs::write(source.join("new"), b"new").unwrap();

    let entry = journal.undo(&id, &guard).unwrap();
    assert!(entry
        .undo_error
        .as_deref()
        .unwrap()
        .contains("no longer a link"));
    assert_eq!(entry.undo, Undo::Available);
    // Nothing was touched.
    assert_eq!(fs::read(source.join("new")).unwrap(), b"new");
    assert!(destination.join("sub/deeper/c").exists());
}

#[test]
fn failed_action_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open_journal(dir.path());
    let source = dir.path().join("src");
    make_tree(&source);
    // The destination is not empty, so the migration refuses at execute.
    let destination = dir.path().join("dst");
    let mut request = MigrateRequest::new(&source, &destination);
    request.reserve = 0;
    let guard = NoForbiddenRules;
    let plan = MigratePlan::new(request, &guard).unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("x"), b"x").unwrap();

    let err = journal.run_migrate(None, &plan, &guard).unwrap_err();
    assert!(matches!(err, JournalError::Action(_)), "{err}");
    let entries = journal.recent(10).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].status, Status::Failed { .. }));
    assert!(!entries[0].can_undo());
}

/// Set in the child process of the crash test.
const CRASH_DIR_ENV: &str = "DISKMATE_JOURNAL_CRASH_TEST_DIR";

#[test]
fn crash_leaves_an_interrupted_entry() {
    if let Some(dir) = std::env::var_os(CRASH_DIR_ENV) {
        // Child: start an operation and die before finishing it.
        let journal = Journal::open(PathBuf::from(dir)).unwrap();
        journal
            .begin(
                Some("crash"),
                Action::Recycle,
                vec![PathBuf::from("C:/crash")],
                1,
            )
            .unwrap();
        std::process::abort();
    }

    let dir = tempfile::tempdir().unwrap();
    let journal_dir = dir.path().join("journal");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "crash_leaves_an_interrupted_entry",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CRASH_DIR_ENV, &journal_dir)
        .status()
        .unwrap();
    assert!(!status.success(), "the child should have crashed");

    let journal = Journal::open(&journal_dir).unwrap();
    let interrupted = journal.interrupted().unwrap();
    assert_eq!(interrupted.len(), 1, "{interrupted:?}");
    let entry = &interrupted[0];
    assert_eq!(entry.status, Status::Interrupted);
    assert_eq!(entry.rule.as_deref(), Some("crash"));
    assert_eq!(entry.paths, vec![PathBuf::from("C:/crash")]);
    assert!(!entry.can_undo());
}
