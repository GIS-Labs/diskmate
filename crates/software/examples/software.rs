//! Lists installed programs by size and possible leftovers of uninstalled
//! programs. Reads only; deletes and uninstalls nothing.
//!
//! ```text
//! cargo run --release -p diskmate-software --example software
//! cargo run --release -p diskmate-software --example software -- --scan C:\
//! ```
//!
//! Without `--scan`, each install folder and leftover candidate is walked
//! on its own; with it, the drive is scanned once and the sizes come from
//! that scan, as in the app.

use std::time::Instant;

use diskmate_scan::{scan, CancelToken, ScanOptions};
use diskmate_software::{
    default_roots, find_leftovers, installed_apps, program_folders, rank, InstalledIndex,
    LeftoverOptions, ScanSizes, SharedDirs, SizeSource,
};

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 20) as f64
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scan_root = match args.as_slice() {
        [flag, root] if flag == "--scan" => Some(root.clone()),
        [] => None,
        _ => {
            eprintln!(r"usage: software [--scan C:\]");
            std::process::exit(2);
        }
    };

    let tree = scan_root.map(|root| {
        let started = Instant::now();
        let output = scan(&ScanOptions::new(&root), &CancelToken::new(), |_| {})
            .unwrap_or_else(|e| panic!("scan failed: {e}"));
        eprintln!("scanned {root} in {:.1?}", started.elapsed());
        output.tree
    });
    let sizes = ScanSizes::new(tree.as_ref());

    let started = Instant::now();
    let apps = installed_apps();
    eprintln!(
        "{} programs in the registry ({:.1?})",
        apps.len(),
        started.elapsed()
    );

    let started = Instant::now();
    let index = InstalledIndex::new(&apps, &program_folders());
    let ranked = rank(apps, &sizes, &SharedDirs::system());
    eprintln!("sized in {:.1?}", started.elapsed());
    let counts = |source| ranked.iter().filter(|r| r.source == source).count();
    println!(
        "programs: {} measured, {} estimated, {} unknown",
        counts(SizeSource::Measured),
        counts(SizeSource::Estimated),
        counts(SizeSource::Unknown)
    );
    println!("\nlargest programs:");
    for (i, r) in ranked.iter().take(10).enumerate() {
        let source = match r.source {
            SizeSource::Measured => "measured",
            SizeSource::Estimated => "estimated",
            SizeSource::Unknown => "unknown",
        };
        println!(
            "{:>2}. {:>9.1} MiB  {:<9}{} {}  [{}]  {}",
            i + 1,
            mib(r.size),
            source,
            if r.shared_dir { " (shared folder)" } else { "" },
            r.app.name,
            r.app.publisher.as_deref().unwrap_or("-"),
            r.measured_dir
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_default()
        );
    }

    let started = Instant::now();
    let leftovers = find_leftovers(
        &default_roots(),
        &index,
        &sizes,
        &LeftoverOptions::default(),
    );
    eprintln!("leftovers looked for in {:.1?}", started.elapsed());
    println!("\nleftover candidates ({}):", leftovers.len());
    for l in &leftovers {
        println!(
            "  {:>9.1} MiB  {:?}  {}",
            mib(l.size),
            l.root,
            l.path.display()
        );
    }
}
