//! Recording and undoing a known folder move, against a stand-in for the
//! known folder API (the real folders of the account are never touched).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use diskmate_actions::{
    DriveKind, KnownFolder, KnownFolders, NoForbiddenRules, Progress, RelocatePlan, RelocateRequest,
};
use diskmate_journal::{Action, Journal, JournalError, Status, Undo};

struct FakeFolders {
    locations: RefCell<HashMap<KnownFolder, PathBuf>>,
    fail_set: Cell<bool>,
}

impl KnownFolders for FakeFolders {
    fn location(&self, folder: KnownFolder) -> io::Result<PathBuf> {
        self.locations
            .borrow()
            .get(&folder)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such folder"))
    }

    fn set_location(&self, folder: KnownFolder, path: &Path) -> io::Result<()> {
        if self.fail_set.get() {
            return Err(io::Error::other("refused by the stand-in"));
        }
        self.locations
            .borrow_mut()
            .insert(folder, path.to_path_buf());
        Ok(())
    }

    fn drive_kind(&self, _path: &Path) -> DriveKind {
        DriveKind::Fixed
    }

    fn free_space(&self, _path: &Path) -> io::Result<u64> {
        Ok(u64::MAX / 2)
    }
}

fn keep_going(_: &Progress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

struct Setup {
    _dir: tempfile::TempDir,
    journal: Journal,
    source: PathBuf,
    destination: PathBuf,
    folders: FakeFolders,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path().join("journal")).unwrap();
    let source = dir.path().join("C/Users/me/Videos");
    fs::create_dir_all(source.join("2024")).unwrap();
    fs::write(source.join("2024/a.mp4"), vec![1u8; 1000]).unwrap();
    fs::write(source.join("b.mp4"), vec![2u8; 24]).unwrap();
    let folders = FakeFolders {
        locations: RefCell::new(HashMap::from([(KnownFolder::Videos, source.clone())])),
        fail_set: Cell::new(false),
    };
    Setup {
        destination: dir.path().join("D/me/Videos"),
        _dir: dir,
        journal,
        source,
        folders,
    }
}

fn plan(s: &Setup) -> RelocatePlan {
    let request = RelocateRequest::new(KnownFolder::Videos, &s.destination)
        .processes(["dmt-not-running.exe"]);
    RelocatePlan::new(request, &s.folders, &NoForbiddenRules).unwrap()
}

#[test]
fn a_move_is_recorded_and_can_be_undone() {
    let s = setup();
    let (id, report) = s
        .journal
        .run_relocate(&plan(&s), &s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    assert_eq!(report.freed, 1024);

    let entry = s.journal.get(&id).unwrap();
    assert_eq!(entry.status, Status::Succeeded);
    assert_eq!(entry.paths, std::slice::from_ref(&s.source));
    assert_eq!(entry.size, 1024);
    assert_eq!(entry.details.freed, 1024);
    assert_eq!(
        entry.action,
        Action::RelocateKnownFolder {
            folder: "videos".into(),
            destination: s.destination.clone(),
            recycled_originals: false,
            processes: vec!["dmt-not-running.exe".into()],
        }
    );
    assert!(entry.can_undo());
    let text = fs::read_to_string(s.journal.dir().join(format!("{id}.json"))).unwrap();
    assert!(
        text.contains("\"type\": \"relocate_known_folder\""),
        "{text}"
    );

    let undone = s
        .journal
        .undo_with(&id, &NoForbiddenRules, &s.folders, &mut keep_going)
        .unwrap();
    assert!(
        matches!(undone.undo, Undo::Done { .. }),
        "{:?}",
        undone.undo
    );
    assert_eq!(undone.undo_error, None);
    assert_eq!(s.folders.location(KnownFolder::Videos).unwrap(), s.source);
    assert_eq!(fs::read(s.source.join("2024/a.mp4")).unwrap().len(), 1000);
    assert!(!s.destination.exists());

    // Once is enough.
    assert!(matches!(
        s.journal
            .undo_with(&id, &NoForbiddenRules, &s.folders, &mut keep_going),
        Err(JournalError::CannotUndo { .. })
    ));
}

#[test]
fn a_cancelled_undo_can_be_tried_again() {
    let s = setup();
    let (id, _) = s
        .journal
        .run_relocate(&plan(&s), &s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    let entry = s
        .journal
        .undo_with(&id, &NoForbiddenRules, &s.folders, &mut |_| {
            ControlFlow::Break(())
        })
        .unwrap();
    assert_eq!(entry.undo, Undo::Available);
    assert!(entry.undo_error.is_some());
    assert_eq!(
        s.folders.location(KnownFolder::Videos).unwrap(),
        s.destination
    );

    let entry = s
        .journal
        .undo_with(&id, &NoForbiddenRules, &s.folders, &mut keep_going)
        .unwrap();
    assert!(matches!(entry.undo, Undo::Done { .. }));
    assert_eq!(s.folders.location(KnownFolder::Videos).unwrap(), s.source);
}

#[test]
fn a_failed_move_is_recorded_and_cannot_be_undone() {
    let s = setup();
    let plan = plan(&s);
    s.folders.fail_set.set(true);
    let err = s
        .journal
        .run_relocate(&plan, &s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap_err();
    assert!(matches!(err, JournalError::Action(_)), "{err}");

    let entries = s.journal.recent(10).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0].status, Status::Failed { .. }));
    assert!(!entries[0].can_undo());
    assert!(s.source.join("b.mp4").is_file());
    assert!(!s.destination.exists());
}
