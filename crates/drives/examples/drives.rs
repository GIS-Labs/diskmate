//! Lists the drives, scans the chosen ones and prints what the disks page
//! would show: usage summary, biggest folders and files, timings.
//!
//! ```text
//! cargo run --release -p diskmate-drives --example drives
//! cargo run --release -p diskmate-drives --example drives -- D E
//! cargo run --release -p diskmate-drives --example drives -- --snapshots <dir> D
//! ```
//!
//! Without letters it scans [`default_selection`] (the fixed drives). NTFS
//! drives are read from the MFT when this process runs as administrator,
//! and walked otherwise.

use std::path::PathBuf;

use diskmate_drives::{default_selection, list, scan_drive, ScanRequest};
use diskmate_growth::{SnapshotStore, DEFAULT_KEEP};
use diskmate_scan::{mft, CancelToken, Progress, ScanOptions, ScanOutput};

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn opt_gib(bytes: Option<u64>) -> String {
    bytes.map_or("?".into(), |b| format!("{:.1} GiB", gib(b)))
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut store = None;
    if let Some(i) = args.iter().position(|a| a == "--snapshots") {
        let dir = args.get(i + 1).cloned().unwrap_or_else(|| {
            eprintln!("--snapshots needs a directory");
            std::process::exit(2);
        });
        store = Some(SnapshotStore::new(PathBuf::from(dir), DEFAULT_KEEP));
        args.drain(i..=i + 1);
    }

    let drives = list();
    println!("drives:");
    for d in &drives {
        println!(
            "  {} {:?}{} fs={} label={} total={} free={} default={}",
            d.name(),
            d.kind,
            if d.system { " (system)" } else { "" },
            d.file_system.as_deref().unwrap_or("-"),
            d.label.as_deref().unwrap_or("-"),
            opt_gib(d.total),
            opt_gib(d.free),
            d.kind.scanned_by_default(),
        );
    }
    let letters: Vec<char> = if args.is_empty() {
        default_selection(&drives)
    } else {
        args.iter()
            .filter_map(|a| a.chars().next())
            .map(|c| c.to_ascii_uppercase())
            .collect()
    };

    let mut read_mft = |options: &ScanOptions,
                        cancel: &CancelToken,
                        progress: &mut dyn FnMut(&Progress)|
     -> Result<ScanOutput, String> {
        mft::scan(options, cancel, progress).map_err(|e| e.to_string())
    };
    for letter in letters {
        let Some(drive) = drives.iter().find(|d| d.letter == letter) else {
            println!("\n{letter}: no such drive");
            continue;
        };
        println!("\n== {} ==", drive.name());
        let report = match scan_drive(
            drive,
            &ScanRequest::default(),
            Some(&mut read_mft),
            store.as_ref(),
            &CancelToken::new(),
            |_| {},
        ) {
            Ok(report) => report,
            Err(err) => {
                println!("not scanned: {err}");
                continue;
            }
        };
        let s = &report.summary;
        println!(
            "read:        {} in {:.1} s{}",
            if report.from_mft { "MFT" } else { "walk" },
            report.read_elapsed.as_secs_f64(),
            report
                .mft_skipped
                .as_ref()
                .map_or(String::new(), |why| format!(" (no MFT: {why})"))
        );
        println!(
            "large files: {:.2} s, {} folders listed, {} files opened",
            report.large_files_elapsed.as_secs_f64(),
            report.large_files.dirs_read,
            report.large_files.files_opened,
        );
        println!(
            "scanned:     {} files, {} folders, {:.1} GiB on disk; used {}, unaccounted {}",
            s.scanned.files,
            s.dirs,
            gib(s.scanned.allocated),
            opt_gib(report.drive.used()),
            opt_gib(s.unaccounted),
        );
        println!("skipped:     {} paths", report.skipped.len());
        println!("top folders:");
        for f in s.top_folders.iter().take(10) {
            println!(
                "  {:>8.2} GiB  {}",
                gib(f.usage.allocated),
                f.path.display()
            );
        }
        println!("biggest files:");
        for f in report.large_files.files.iter().take(10) {
            println!("  {:>8.2} GiB  {}", gib(f.allocated), f.path.display());
        }
        if let Some(snapshot) = &report.snapshot {
            match snapshot {
                Ok(path) => println!("snapshot:    {}", path.display()),
                Err(err) => println!("snapshot:    not saved: {err}"),
            }
        }
    }
}
