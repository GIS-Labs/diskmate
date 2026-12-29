//! Scans directory trees built in a temporary directory.

use std::fs;
use std::path::Path;
use std::time::Duration;

use diskmate_scan::{scan, CancelToken, FileKind, ScanError, ScanOptions, Usage};

fn write(path: &Path, len: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; len]).unwrap();
}

/// root/
///   a.bin            100
///   docs/
///     b.bin         2000
///     deep/
///       c.bin       5000
///       d.bin          0
///   empty/
///   media/
///     e.bin        70000
fn build(root: &Path) {
    write(&root.join("a.bin"), 100);
    write(&root.join("docs/b.bin"), 2000);
    write(&root.join("docs/deep/c.bin"), 5000);
    write(&root.join("docs/deep/d.bin"), 0);
    fs::create_dir_all(root.join("empty")).unwrap();
    write(&root.join("media/e.bin"), 70000);
}

fn total(output: &diskmate_scan::ScanOutput, path: &Path) -> Usage {
    let id = output.tree.find(path).expect("directory in tree");
    output.tree.node(id).total
}

#[test]
fn aggregates_sizes_per_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    build(root);

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let tree = &output.tree;

    assert_eq!(tree.len(), 5, "root, docs, deep, empty, media");
    assert!(output.skipped.is_empty(), "{:?}", output.skipped);

    let all = tree.node(tree.root()).total;
    assert_eq!(all.files, 5);
    assert_eq!(all.logical, 100 + 2000 + 5000 + 70000);
    assert_eq!(tree.node(tree.root()).own.logical, 100);

    let docs = total(&output, &root.join("docs"));
    assert_eq!((docs.files, docs.logical), (3, 7000));
    let deep = total(&output, &root.join("docs").join("deep"));
    assert_eq!((deep.files, deep.logical), (2, 5000));
    let empty = total(&output, &root.join("empty"));
    assert_eq!(empty, Usage::default());
    let media = total(&output, &root.join("media"));
    assert_eq!((media.files, media.logical), (1, 70000));

    // On-disk size is at least the data size for non-empty files and is
    // aggregated the same way.
    assert!(media.allocated >= 70000);
    assert!(all.allocated >= media.allocated + docs.allocated);
    assert_eq!(
        all.allocated,
        tree.node(tree.root()).own.allocated + docs.allocated + empty.allocated + media.allocated
    );
}

#[test]
fn tree_paths_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    build(root);

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let deep = root.join("docs").join("deep");
    let id = output.tree.find(&deep).unwrap();
    assert_eq!(output.tree.path(id), deep);
    assert_eq!(output.tree.find(&root.join("missing")), None);
    assert_eq!(output.tree.find(Path::new("/elsewhere")), None);
}

#[test]
fn counts_hidden_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join(".hidden/file.bin"), 300);
    write(&root.join(".dotfile"), 40);

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (2, 340));
}

#[test]
fn excluded_directories_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    build(root);

    let mut options = ScanOptions::new(root);
    options.exclude_dirs = vec![root.join("media")];
    let output = scan(&options, &CancelToken::new(), |_| {}).unwrap();

    assert_eq!(output.tree.find(&root.join("media")), None);
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (4, 7100));
}

/// root/
///   a/
///     x.bin  4000  (linked as a/b/x2.bin and outside/x3.bin)
///     b/
///       x2.bin
///       y.bin   300  (linked as a/y2.bin)
///     y2.bin
///   outside/
///     x3.bin
#[test]
fn hard_links_count_once_where_deleting_frees_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("a/x.bin"), 4000);
    write(&root.join("a/b/y.bin"), 300);
    fs::hard_link(root.join("a/x.bin"), root.join("a/b/x2.bin")).unwrap();
    fs::hard_link(root.join("a/b/y.bin"), root.join("a/y2.bin")).unwrap();
    fs::create_dir_all(root.join("outside")).unwrap();
    fs::hard_link(root.join("a/x.bin"), root.join("outside/x3.bin")).unwrap();

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (2, 4300), "each file once");
    // x has links in a and outside: it sits in the root.
    assert_eq!(output.tree.node(output.tree.root()).own.logical, 4000);
    // y has links in a and a/b: it sits in a.
    assert_eq!(total(&output, &root.join("a")).logical, 300);
    assert_eq!(total(&output, &root.join("a/b")), Usage::default());

    // Scanning only a: x has a link outside, so deleting a would not free
    // it and it is not counted.
    let output = scan(
        &ScanOptions::new(root.join("a")),
        &CancelToken::new(),
        |_| {},
    )
    .unwrap();
    let a = output.tree.node(output.tree.root()).total;
    assert_eq!((a.files, a.logical), (1, 300));
}

#[test]
fn reports_progress_and_finishes_with_totals() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    build(root);

    let mut options = ScanOptions::new(root);
    options.progress_interval = Duration::ZERO;
    let mut reports = Vec::new();
    scan(&options, &CancelToken::new(), |p| reports.push(p.clone())).unwrap();

    assert!(reports.len() > 1);
    let last = reports.last().unwrap();
    assert_eq!(last.files, 5);
    assert_eq!(last.dirs, 5);
    assert_eq!(last.logical, 77100);
    assert!(last.current_dir.starts_with(root));
    assert!(reports.windows(2).all(|w| w[0].files <= w[1].files));
}

#[test]
fn cancelled_scan_returns_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    build(root);

    let cancel = CancelToken::new();
    cancel.cancel();
    let result = scan(&ScanOptions::new(root), &cancel, |_| {});
    assert!(matches!(result, Err(ScanError::Cancelled)));
}

#[test]
fn cancelling_from_progress_callback_stops_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for i in 0..50 {
        write(&root.join(format!("d{i}/f.bin")), 10);
    }

    let mut options = ScanOptions::new(root);
    options.progress_interval = Duration::ZERO;
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let mut calls = 0;
    let result = scan(&options, &cancel, |_| {
        calls += 1;
        token.cancel();
    });
    assert!(matches!(result, Err(ScanError::Cancelled)));
    assert_eq!(calls, 1);
}

#[test]
fn missing_root_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = scan(
        &ScanOptions::new(dir.path().join("nope")),
        &CancelToken::new(),
        |_| {},
    );
    assert!(matches!(result, Err(ScanError::Root { .. })));
}

#[test]
fn file_root_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt");
    write(&file, 1);
    let result = scan(&ScanOptions::new(&file), &CancelToken::new(), |_| {});
    assert!(matches!(result, Err(ScanError::NotADirectory(_))));
}

/// A junction (Windows) or symlink (Unix) to a directory must not be walked,
/// otherwise its target would be counted twice.
#[test]
fn does_not_follow_directory_links() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("real/big.bin"), 9000);
    let link = root.join("link");
    if !make_dir_link(&root.join("real"), &link) {
        eprintln!("skipping: cannot create a directory link here");
        return;
    }
    assert!(link.join("big.bin").exists());

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (1, 9000));
    assert_eq!(output.tree.find(&link), None);
}

#[cfg(windows)]
fn make_dir_link(target: &Path, link: &Path) -> bool {
    // Junctions need no special privilege, unlike symlinks.
    std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
fn make_dir_link(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

/// Directories that cannot be read are recorded and the scan carries on.
#[cfg(unix)]
#[test]
fn unreadable_directory_is_skipped() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("ok/a.bin"), 10);
    write(&root.join("locked/b.bin"), 20);
    let locked = root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        // Running as root: permissions are not enforced.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(output.skipped.len(), 1, "{:?}", output.skipped);
    assert_eq!(output.skipped[0].path, locked);
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (1, 10));
    assert!(output.tree.find(&locked).is_some());
}

/// Directories that cannot be read are recorded and the scan carries on.
#[cfg(windows)]
#[test]
fn unreadable_directory_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("ok/a.bin"), 10);
    write(&root.join("locked/b.bin"), 20);
    let locked = root.join("locked");
    let user = std::env::var("USERNAME").unwrap();
    let denied = std::process::Command::new("icacls")
        .arg(&locked)
        .args(["/deny", &format!("{user}:(RD)")])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if !denied || fs::read_dir(&locked).is_ok() {
        eprintln!("skipping: cannot deny read access here");
        return;
    }

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {});
    let _ = std::process::Command::new("icacls")
        .arg(&locked)
        .args(["/remove:d", &user])
        .output();
    let output = output.unwrap();

    assert_eq!(output.skipped.len(), 1, "{:?}", output.skipped);
    assert_eq!(output.skipped[0].path, locked);
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!((all.files, all.logical), (1, 10));
}

/// Files compressed by `compact /exe` look like ordinary files from outside;
/// only their stored size shows the compression.
#[cfg(windows)]
#[test]
fn files_windows_compressed_count_with_their_stored_size() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("text.txt");
    fs::write(&file, "diskmate compression test line\n".repeat(100_000)).unwrap();
    let status = std::process::Command::new("compact.exe")
        .args(["/c", "/exe:xpress4k"])
        .arg(&file)
        .stdout(std::process::Stdio::null())
        .status();
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("compact /exe is not available here; skipping");
        return;
    }

    let output = scan(&ScanOptions::new(dir.path()), &CancelToken::new(), |_| {}).unwrap();
    let all = output.tree.node(output.tree.root()).total;
    assert_eq!(all.logical, 3_100_000);
    assert!(all.allocated < all.logical / 4, "{all:?}");
}

#[test]
fn records_the_space_of_each_kind_of_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("media/clip.mp4"), 70000);
    write(&root.join("media/photo.JPG"), 3000);
    write(&root.join("media/notes"), 10);

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let tree = &output.tree;
    assert!(tree.has_kinds());
    let media = tree.find(&root.join("media")).unwrap();
    let kinds = tree.kinds(media);
    let own = tree.node(media).own.allocated;
    assert_eq!(kinds.dominant(), Some(FileKind::Video));
    assert!(kinds.bytes(FileKind::Video) >= 70000);
    assert!(kinds.bytes(FileKind::Image) >= 3000);
    assert!(kinds.bytes(FileKind::Other) > 0);
    let counted: u64 = FileKind::ALL.iter().map(|&k| kinds.bytes(k)).sum();
    // Whole KiB per file, so at most 1 KiB more per file.
    assert!(
        counted >= own && counted <= own + 3 * 1024,
        "{counted} {own}"
    );
    assert!(tree.kinds(tree.root()).is_empty());
}

#[test]
fn files_of_no_known_kind_in_cache_folders_are_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Browser/Cache/Cache_Data/f_000001"), 9000);
    write(&root.join("Browser/Cache/Cache_Data/index.png"), 100);
    write(&root.join("Browser/Profile/f_000002"), 500);

    let output = scan(&ScanOptions::new(root), &CancelToken::new(), |_| {}).unwrap();
    let tree = &output.tree;
    let data = tree.find(&root.join("Browser/Cache/Cache_Data")).unwrap();
    assert!(tree.kinds(data).bytes(FileKind::Cache) >= 9000);
    assert!(tree.kinds(data).bytes(FileKind::Image) > 0);
    let profile = tree.find(&root.join("Browser/Profile")).unwrap();
    assert_eq!(tree.kinds(profile).dominant(), Some(FileKind::Other));
}
