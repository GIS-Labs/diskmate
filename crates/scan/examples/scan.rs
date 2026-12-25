//! Scans a drive or directory and prints a summary.
//!
//! ```text
//! cargo run --release -p diskmate-scan --example scan -- C:\
//! ```

use std::io::Write;

use diskmate_scan::{scan, CancelToken, NodeId, ScanOptions};

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let options = ScanOptions::new(&root);
    let cancel = CancelToken::new();

    let output = scan(&options, &cancel, |p| {
        eprint!(
            "\r{:>10} files {:>8.2} GiB  {:<60.60}",
            p.files,
            gib(p.logical),
            p.current_dir.display().to_string()
        );
        let _ = std::io::stderr().flush();
    });
    eprintln!();

    let output = match output {
        Ok(output) => output,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };
    let tree = &output.tree;
    let total = tree.node(tree.root()).total;
    println!("root:        {root}");
    println!("elapsed:     {:.1} s", output.elapsed.as_secs_f64());
    println!("directories: {}", tree.len());
    println!("files:       {}", total.files);
    println!(
        "size:        {:.2} GiB ({} bytes)",
        gib(total.logical),
        total.logical
    );
    println!(
        "on disk:     {:.2} GiB ({} bytes)",
        gib(total.allocated),
        total.allocated
    );
    println!("skipped:     {}", output.skipped.len());
    for skipped in output.skipped.iter().take(10) {
        println!("  {}: {}", skipped.path.display(), skipped.reason);
    }

    let mut children: Vec<NodeId> = tree.node(tree.root()).children.clone();
    children.sort_by_key(|id| std::cmp::Reverse(tree.node(*id).total.logical));
    println!("largest top-level directories:");
    for id in children.iter().take(15) {
        let node = tree.node(*id);
        println!(
            "  {:>8.2} GiB  {:>8.2} GiB on disk  {}",
            gib(node.total.logical),
            gib(node.total.allocated),
            tree.path(*id).display()
        );
    }
}
