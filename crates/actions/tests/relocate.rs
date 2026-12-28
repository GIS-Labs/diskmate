//! Moving known folders, against a stand-in for Windows' known folder API:
//! nothing here changes the real Downloads, Documents, ... of the account
//! running the tests. Everything happens inside temporary directories.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use diskmate_actions::{
    undo_relocation, ActionError, DriveKind, KnownFolder, KnownFolders, NoForbiddenRules, Phase,
    Progress, RelocatePlan, RelocateRequest, Size,
};

/// Stand-in for the known folder API: locations live in a map; the drive
/// kind, free space and a failing `set_location` can be chosen per test.
struct FakeFolders {
    locations: RefCell<HashMap<KnownFolder, PathBuf>>,
    drive: Cell<DriveKind>,
    free: Cell<u64>,
    fail_set: Cell<bool>,
}

impl FakeFolders {
    fn new() -> Self {
        FakeFolders {
            locations: RefCell::default(),
            drive: Cell::new(DriveKind::Fixed),
            free: Cell::new(u64::MAX / 2),
            fail_set: Cell::new(false),
        }
    }

    fn with(self, folder: KnownFolder, path: &Path) -> Self {
        self.locations
            .borrow_mut()
            .insert(folder, path.to_path_buf());
        self
    }

    fn get(&self, folder: KnownFolder) -> PathBuf {
        self.locations.borrow()[&folder].clone()
    }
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
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused by the stand-in",
            ));
        }
        self.locations
            .borrow_mut()
            .insert(folder, path.to_path_buf());
        Ok(())
    }

    fn drive_kind(&self, _path: &Path) -> DriveKind {
        self.drive.get()
    }

    fn free_space(&self, _path: &Path) -> io::Result<u64> {
        Ok(self.free.get())
    }
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

/// A Downloads folder of 3 files, 600 bytes.
fn make_downloads(root: &Path) -> Size {
    write(&root.join("setup.exe"), 100);
    write(&root.join("photos/a.jpg"), 200);
    write(&root.join("photos/2024/b.jpg"), 300);
    fs::create_dir_all(root.join("empty")).unwrap();
    Size {
        files: 3,
        bytes: 600,
    }
}

/// `C/Users/me/Downloads` (the folder) and `D/me/Downloads` (where it goes)
/// inside a temporary directory.
struct Setup {
    _dir: tempfile::TempDir,
    source: PathBuf,
    destination: PathBuf,
    folders: FakeFolders,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("C/Users/me/Downloads");
    let destination = dir.path().join("D/me/Downloads");
    make_downloads(&source);
    let folders = FakeFolders::new()
        .with(KnownFolder::Downloads, &source)
        .with(
            KnownFolder::Documents,
            &dir.path().join("C/Users/me/Documents"),
        );
    Setup {
        _dir: dir,
        source,
        destination,
        folders,
    }
}

fn keep_going(_: &Progress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[test]
fn moves_the_folder_and_points_windows_at_it() {
    let s = setup();
    let request = RelocateRequest::new(KnownFolder::Downloads, &s.destination);
    let plan = RelocatePlan::new(request, &s.folders, &NoForbiddenRules).unwrap();
    assert_eq!(plan.source(), s.source);
    assert_eq!(
        plan.preview().total,
        Size {
            files: 3,
            bytes: 600
        }
    );
    assert_eq!(plan.preview().frees, Some(600));
    assert!(plan.running().is_empty());

    let mut seen: Vec<(Phase, u64)> = Vec::new();
    let report = plan
        .execute(&s.folders, &NoForbiddenRules, &mut |p| {
            seen.push((p.phase, p.done.files));
            ControlFlow::Continue(())
        })
        .unwrap();

    assert_eq!(s.folders.get(KnownFolder::Downloads), s.destination);
    assert_eq!(
        report.copied,
        Size {
            files: 3,
            bytes: 600
        }
    );
    assert_eq!(report.freed, 600);
    assert_eq!(report.leftover, None);
    assert!(!s.source.exists());
    assert_eq!(
        fs::read(s.destination.join("photos/2024/b.jpg"))
            .unwrap()
            .len(),
        300
    );
    assert!(s.destination.join("empty").is_dir());
    // Progress after every file, then each later phase once, in order.
    let phases: Vec<Phase> = seen.iter().map(|(p, _)| *p).collect();
    assert_eq!(
        phases,
        [
            Phase::Copying,
            Phase::Copying,
            Phase::Copying,
            Phase::Verifying,
            Phase::Switching,
            Phase::CleaningUp
        ]
    );
    assert_eq!(seen[2].1, 3);
}

#[test]
fn cancel_while_copying_changes_nothing() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut |p| {
            if p.done.files >= 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_err();
    assert!(matches!(err, ActionError::Cancelled), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
    assert!(!s.destination.exists());
    // The parents created for the copy are gone again.
    assert!(!s.destination.parent().unwrap().exists());
    assert_eq!(
        tree_size(&s.source),
        Size {
            files: 3,
            bytes: 600
        }
    );
}

#[test]
fn cancel_while_verifying_changes_nothing() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut |p| {
            if p.phase == Phase::Verifying {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_err();
    assert!(matches!(err, ActionError::Cancelled), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
    assert!(!s.destination.exists());
}

#[test]
fn failing_to_switch_the_location_rolls_back() {
    let s = setup();
    // An empty destination folder exists already; it is kept.
    fs::create_dir_all(&s.destination).unwrap();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    s.folders.fail_set.set(true);
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap_err();
    assert!(matches!(err, ActionError::Io { .. }), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
    assert!(s.destination.is_dir());
    assert_eq!(fs::read_dir(&s.destination).unwrap().count(), 0);
    assert_eq!(
        tree_size(&s.source),
        Size {
            files: 3,
            bytes: 600
        }
    );
}

/// A file another program holds open cannot be copied: the copy is
/// removed and the folder stays where it was.
#[cfg(windows)]
#[test]
fn failing_copy_rolls_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(s.source.join("photos/a.jpg"))
        .unwrap();
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap_err();
    drop(locked);
    assert!(matches!(err, ActionError::InUse { .. }), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
    assert!(!s.destination.exists());
    assert_eq!(
        tree_size(&s.source),
        Size {
            files: 3,
            bytes: 600
        }
    );
}

#[test]
fn refuses_unsuitable_drives() {
    for drive in [
        DriveKind::System,
        DriveKind::Network,
        DriveKind::Removable,
        DriveKind::Optical,
        DriveKind::Unknown,
    ] {
        let s = setup();
        s.folders.drive.set(drive);
        let err = RelocatePlan::new(
            RelocateRequest::new(KnownFolder::Downloads, &s.destination),
            &s.folders,
            &NoForbiddenRules,
        )
        .unwrap_err();
        assert!(
            matches!(err, ActionError::UnsuitableDrive { drive: d, .. } if d == drive),
            "{drive:?}: {err}"
        );
    }
}

#[test]
fn refuses_without_enough_space() {
    let s = setup();
    let request = RelocateRequest::new(KnownFolder::Downloads, &s.destination);
    let plan = RelocatePlan::new(request.clone(), &s.folders, &NoForbiddenRules).unwrap();
    s.folders.free.set(request.reserve + 599);
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap_err();
    assert!(
        matches!(err, ActionError::NotEnoughSpace { needed, .. } if needed == request.reserve + 600),
        "{err}"
    );
    assert!(!s.destination.exists());
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
}

#[test]
fn refuses_bad_destinations() {
    let s = setup();
    let refuse = |destination: PathBuf| {
        RelocatePlan::new(
            RelocateRequest::new(KnownFolder::Downloads, destination),
            &s.folders,
            &NoForbiddenRules,
        )
        .unwrap_err()
    };
    // Inside the folder itself.
    assert!(matches!(
        refuse(s.source.join("sub")),
        ActionError::Invalid(_)
    ));
    // Not empty.
    write(&s.destination.join("x"), 1);
    assert!(matches!(
        refuse(s.destination.clone()),
        ActionError::Invalid(_)
    ));
    // Not absolute.
    assert!(matches!(
        refuse(PathBuf::from("relative/Downloads")),
        ActionError::UnsafePath { .. }
    ));
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
}

/// Moving a folder that holds another known folder would delete that
/// folder's files from under it.
#[test]
fn refuses_a_folder_that_holds_another_known_folder() {
    let s = setup();
    let pictures = s.source.join("photos");
    s.folders
        .locations
        .borrow_mut()
        .insert(KnownFolder::Pictures, pictures);
    let err = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap_err();
    assert!(
        matches!(&err, ActionError::Invalid(m) if m.contains("pictures")),
        "{err}"
    );
}

#[test]
fn refuses_when_the_folder_moved_since_the_plan() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    let elsewhere = s.source.with_file_name("Elsewhere");
    make_downloads(&elsewhere);
    s.folders
        .locations
        .borrow_mut()
        .insert(KnownFolder::Downloads, elsewhere.clone());
    let err = plan
        .execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap_err();
    assert!(matches!(err, ActionError::Invalid(_)), "{err}");
    assert!(!s.destination.exists());
    assert!(elsewhere.is_dir() && s.source.is_dir());
}

#[test]
fn undo_moves_the_folder_back() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    plan.execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    // A file added at the new location comes back, too.
    write(&s.destination.join("new.txt"), 50);

    let report = undo_relocation(
        KnownFolder::Downloads,
        &s.source,
        &s.destination,
        &[],
        0,
        &s.folders,
        &NoForbiddenRules,
        &mut keep_going,
    )
    .unwrap();
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.source);
    assert_eq!(
        report.copied,
        Size {
            files: 4,
            bytes: 650
        }
    );
    assert_eq!(report.leftover, None);
    assert!(!s.destination.exists());
    assert_eq!(fs::read(s.source.join("new.txt")).unwrap().len(), 50);
    assert_eq!(
        tree_size(&s.source),
        Size {
            files: 4,
            bytes: 650
        }
    );
}

#[test]
fn cancelled_undo_leaves_the_folder_at_the_destination() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    plan.execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();

    let err = undo_relocation(
        KnownFolder::Downloads,
        &s.source,
        &s.destination,
        &[],
        0,
        &s.folders,
        &NoForbiddenRules,
        &mut |p| {
            if p.done.files >= 1 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    )
    .unwrap_err();
    assert!(matches!(err, ActionError::Cancelled), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.destination);
    assert!(!s.source.exists());
    assert_eq!(
        tree_size(&s.destination),
        Size {
            files: 3,
            bytes: 600
        }
    );
}

#[test]
fn undo_refuses_when_things_changed() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    plan.execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    let undo = |folders: &FakeFolders| {
        undo_relocation(
            KnownFolder::Downloads,
            &s.source,
            &s.destination,
            &[],
            0,
            folders,
            &NoForbiddenRules,
            &mut keep_going,
        )
    };

    // Something new at the old location.
    write(&s.source.join("new.txt"), 1);
    assert!(matches!(undo(&s.folders), Err(ActionError::Invalid(_))));
    fs::remove_dir_all(&s.source).unwrap();

    // The folder was moved again since.
    let other = s.destination.with_file_name("Other");
    s.folders
        .locations
        .borrow_mut()
        .insert(KnownFolder::Downloads, other);
    assert!(matches!(undo(&s.folders), Err(ActionError::Invalid(_))));
    assert!(s.destination.is_dir());
}

/// Moving back fails at the last step: the copy is removed and Windows keeps
/// using the destination.
#[test]
fn undo_rolls_back_when_the_location_cannot_be_switched() {
    let s = setup();
    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Downloads, &s.destination),
        &s.folders,
        &NoForbiddenRules,
    )
    .unwrap();
    plan.execute(&s.folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    s.folders.fail_set.set(true);
    let err = undo_relocation(
        KnownFolder::Downloads,
        &s.source,
        &s.destination,
        &[],
        0,
        &s.folders,
        &NoForbiddenRules,
        &mut keep_going,
    )
    .unwrap_err();
    assert!(matches!(err, ActionError::Io { .. }), "{err}");
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.destination);
    assert!(!s.source.exists());
    assert_eq!(
        tree_size(&s.destination),
        Size {
            files: 3,
            bytes: 600
        }
    );
}

/// Files and bytes below `root`.
fn tree_size(root: &Path) -> Size {
    let mut size = Size::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                size.files += 1;
                size.bytes += meta.len();
            }
        }
    }
    size
}

/// Windows puts directory links named `My Music`, `My Pictures` and
/// `My Videos` in every new account's Documents, pointing at Music, ...
/// Moving Documents leaves them out (as Explorer does) and does not touch
/// what they point at; any other link still makes the move fail.
#[cfg(windows)]
#[test]
fn documents_moves_without_its_compatibility_links() {
    let dir = tempfile::tempdir().unwrap();
    let documents = dir.path().join("C/Users/me/Documents");
    let music = dir.path().join("C/Users/me/Music");
    let destination = dir.path().join("D/me/Documents");
    write(&documents.join("report.docx"), 10);
    write(&music.join("song.mp3"), 20);
    junction::create(&music, documents.join("My Music")).unwrap();
    let folders = FakeFolders::new()
        .with(KnownFolder::Documents, &documents)
        .with(KnownFolder::Music, &music);

    // Links the user made are refused: one with an ordinary name, and one
    // with a compatibility name that points somewhere else.
    let other = dir.path().join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    for name in ["Projects", "My Videos"] {
        junction::create(&other, documents.join(name)).unwrap();
        let plan = RelocatePlan::new(
            RelocateRequest::new(KnownFolder::Documents, &destination),
            &folders,
            &NoForbiddenRules,
        )
        .unwrap();
        let err = plan
            .execute(&folders, &NoForbiddenRules, &mut keep_going)
            .unwrap_err();
        assert!(matches!(err, ActionError::Invalid(_)), "{name}: {err}");
        assert_eq!(folders.get(KnownFolder::Documents), documents);
        assert!(!destination.exists());
        fs::remove_dir(documents.join(name)).unwrap();
    }

    let plan = RelocatePlan::new(
        RelocateRequest::new(KnownFolder::Documents, &destination),
        &folders,
        &NoForbiddenRules,
    )
    .unwrap();
    let report = plan
        .execute(&folders, &NoForbiddenRules, &mut keep_going)
        .unwrap();
    assert_eq!(
        report.copied,
        Size {
            files: 1,
            bytes: 10
        }
    );
    assert_eq!(report.leftover, None);
    assert_eq!(folders.get(KnownFolder::Documents), destination);
    assert!(destination.join("report.docx").is_file());
    assert!(fs::symlink_metadata(destination.join("My Music")).is_err());
    assert!(!documents.exists());
    assert_eq!(fs::read(music.join("song.mp3")).unwrap().len(), 20);
}

/// The originals go to the recycle bin: nothing is freed until it is
/// emptied, and the entry is purged again at the end.
#[cfg(windows)]
#[test]
fn originals_can_go_to_the_recycle_bin() {
    use diskmate_actions::Cleanup;
    let s = setup();
    let request =
        RelocateRequest::new(KnownFolder::Downloads, &s.destination).cleanup(Cleanup::RecycleBin);
    let plan = RelocatePlan::new(request, &s.folders, &NoForbiddenRules).unwrap();
    assert_eq!(plan.preview().frees, Some(0));
    let result = plan.execute(&s.folders, &NoForbiddenRules, &mut keep_going);

    // The temporary directory's name is unique; short (8.3) and long forms
    // of the path above it may differ.
    let tag = s.source.ancestors().nth(4).unwrap().file_name().unwrap();
    let tag = tag.to_string_lossy().to_lowercase();
    let ours: Vec<_> = trash::os_limited::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| {
            item.original_path()
                .to_string_lossy()
                .to_lowercase()
                .contains(&tag)
        })
        .collect();
    let found = ours.len();
    if !ours.is_empty() {
        let _ = trash::os_limited::purge_all(ours);
    }

    let report = result.unwrap();
    assert_eq!(report.recycled, std::slice::from_ref(&s.source));
    assert_eq!(report.freed, 0);
    assert_eq!(report.leftover, None);
    assert!(!s.source.exists());
    assert_eq!(found, 1);
    assert_eq!(s.folders.get(KnownFolder::Downloads), s.destination);
}
