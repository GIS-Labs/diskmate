//! Scans a drive, saves a snapshot of it and prints how big the snapshot is
//! and how long it took; with an earlier snapshot of the drive in the same
//! directory, also prints what grew.
//!
//! ```text
//! cargo run --release -p diskmate-growth --example snapshot -- C:\ <dir>
//! cargo run --release -p diskmate-growth --example snapshot -- --mft C:\ <dir>
//! ```
//!
//! `--mft` reads the NTFS master file table, as the app does when it has
//! administrator rights; it needs an administrator prompt.

use std::path::PathBuf;
use std::time::{Instant, SystemTime};

use diskmate_growth::{compare, CompareOptions, Limits, Snapshot, SnapshotStore, DEFAULT_KEEP};
use diskmate_scan::{mft, scan, CancelToken, ScanOptions};

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 20) as f64
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let use_mft = args.first().is_some_and(|a| a == "--mft");
    if use_mft {
        args.remove(0);
    }
    let [root, dir] = args.as_slice() else {
        eprintln!("usage: snapshot [--mft] <drive root, e.g. C:\\> <snapshot dir>");
        std::process::exit(2);
    };
    let drive = root.chars().next().unwrap_or('C');

    let options = ScanOptions::new(root);
    let cancel = CancelToken::new();
    let output = if use_mft {
        mft::scan(&options, &cancel, |_| {}).map_err(|e| e.to_string())
    } else {
        scan(&options, &cancel, |_| {}).map_err(|e| e.to_string())
    };
    let output = output.unwrap_or_else(|err| {
        eprintln!("error: {err}");
        std::process::exit(1);
    });
    let tree = &output.tree;
    println!(
        "scan:      {:.1} s, {} directories, {:.0} MiB on disk",
        output.elapsed.as_secs_f64(),
        tree.len(),
        mib(tree.node(tree.root()).total.allocated)
    );

    let started = Instant::now();
    let snapshot = Snapshot::from_tree(tree, drive, SystemTime::now(), Limits::default());
    let built = started.elapsed();
    let store = SnapshotStore::new(PathBuf::from(dir), DEFAULT_KEEP);
    let started = Instant::now();
    let path = store.save(&snapshot).unwrap_or_else(|err| {
        eprintln!("error: {err}");
        std::process::exit(1);
    });
    let written = started.elapsed();
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let started = Instant::now();
    let loaded = SnapshotStore::load(&path).expect("snapshot reads back");
    let read = started.elapsed();
    assert_eq!(loaded, snapshot);

    println!("folders:   {}", snapshot.folders().len());
    println!(
        "file:      {} ({:.0} KiB)",
        path.display(),
        size as f64 / 1024.0
    );
    println!(
        "timing:    build {:.1} ms, write {:.1} ms, read {:.1} ms",
        built.as_secs_f64() * 1000.0,
        written.as_secs_f64() * 1000.0,
        read.as_secs_f64() * 1000.0
    );

    if let Ok(Some((older, newer))) = store.latest_pair(drive) {
        let growth = compare(&older, &newer, &CompareOptions::default());
        println!(
            "growth:    {:+.1} MiB since the previous snapshot",
            growth.total.delta() as f64 / (1u64 << 20) as f64
        );
        for folder in &growth.top {
            println!(
                "  {:+10.1} MiB  {}",
                folder.delta() as f64 / (1u64 << 20) as f64,
                folder.path
            );
        }
    }
}
