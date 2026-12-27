//! Scans a drive or directory and prints a summary.
//!
//! ```text
//! cargo run --release -p diskmate-scan --example scan -- C:\
//! cargo run --release -p diskmate-scan --example scan -- --mft C:\
//! cargo run --release -p diskmate-scan --example scan -- --compare C:\
//! ```
//!
//! `--mft` reads the NTFS master file table instead of walking the
//! directories; `--compare` does both and prints the differences. Both need
//! an administrator prompt.

use std::io::Write;
use std::path::PathBuf;

use diskmate_scan::{mft, scan, CancelToken, DirTree, NodeId, Progress, ScanOptions, ScanOutput};

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn show_progress(p: &Progress) {
    eprint!(
        "\r{:>10} files {:>8.2} GiB  {:<60.60}",
        p.files,
        gib(p.logical),
        p.current_dir.display().to_string()
    );
    let _ = std::io::stderr().flush();
}

fn run(root: &str, use_mft: bool) -> ScanOutput {
    let options = ScanOptions::new(root);
    let cancel = CancelToken::new();
    let output = if use_mft {
        mft::scan(&options, &cancel, show_progress).map_err(|e| e.to_string())
    } else {
        scan(&options, &cancel, show_progress).map_err(|e| e.to_string())
    };
    eprintln!();
    match output {
        Ok(output) => output,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

fn summary(label: &str, output: &ScanOutput) {
    let tree = &output.tree;
    let total = tree.node(tree.root()).total;
    println!("[{label}]");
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
}

fn largest(tree: &DirTree) {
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

fn percent(a: u64, b: u64) -> f64 {
    if b == 0 {
        0.0
    } else {
        (a as f64 - b as f64) / b as f64 * 100.0
    }
}

/// Directories down to `depth` levels whose sizes differ most.
fn differences(walk: &DirTree, fast: &DirTree, depth: usize) {
    let root = PathBuf::from(&walk.node(walk.root()).name);
    let mut rows: Vec<(i128, PathBuf, u64, Option<u64>)> = Vec::new();
    let mut stack = vec![(walk.root(), 0usize)];
    while let Some((id, d)) = stack.pop() {
        let path = walk.path(id);
        let w = walk.node(id).total.allocated;
        let f = fast.find(&path).map(|n| fast.node(n).total.allocated);
        rows.push((
            (i128::from(f.unwrap_or(0)) - i128::from(w)).abs(),
            path,
            w,
            f,
        ));
        if d < depth {
            stack.extend(walk.node(id).children.iter().map(|c| (*c, d + 1)));
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    println!("largest differences in on-disk size (walk vs MFT), down to {depth} levels:");
    for (_, path, w, f) in rows.iter().skip(1).take(20) {
        let shown = path.strip_prefix(&root).unwrap_or(path);
        match f {
            Some(f) => println!(
                "  {:>9.3} GiB  {:>9.3} GiB  {:+8.2}%  {}",
                gib(*w),
                gib(*f),
                percent(*f, *w),
                shown.display()
            ),
            None => println!(
                "  {:>9.3} GiB  {:>13}  {}",
                gib(*w),
                "not in MFT",
                shown.display()
            ),
        }
    }
    // Directories only the MFT has, below the root.
    let mut only_fast: Vec<(u64, PathBuf)> = fast
        .node(fast.root())
        .children
        .iter()
        .filter_map(|c| {
            let path = fast.path(*c);
            walk.find(&path)
                .is_none()
                .then(|| (fast.node(*c).total.allocated, path))
        })
        .collect();
    only_fast.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (size, path) in only_fast.iter().take(10) {
        println!(
            "  only in MFT: {:>9.3} GiB  {}",
            gib(*size),
            path.strip_prefix(&root).unwrap_or(path).display()
        );
    }
}

fn main() {
    let mut use_mft = false;
    let mut compare = false;
    let mut root = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--mft" => use_mft = true,
            "--compare" => compare = true,
            _ => root = Some(arg),
        }
    }
    let root = root.unwrap_or_else(|| ".".to_owned());
    println!("root:        {root}");

    if compare {
        let fast = run(&root, true);
        let walk = run(&root, false);
        summary("MFT", &fast);
        summary("walk", &walk);
        let (f, w) = (
            fast.tree.node(fast.tree.root()).total,
            walk.tree.node(walk.tree.root()).total,
        );
        println!("[MFT vs walk]");
        println!(
            "speed-up:    {:.1}x",
            walk.elapsed.as_secs_f64() / fast.elapsed.as_secs_f64().max(1e-9)
        );
        println!("files:       {:+.3}%", percent(f.files, w.files));
        println!("size:        {:+.3}%", percent(f.logical, w.logical));
        println!("on disk:     {:+.3}%", percent(f.allocated, w.allocated));
        differences(&walk.tree, &fast.tree, 3);
        return;
    }

    let output = run(&root, use_mft);
    summary(if use_mft { "MFT" } else { "walk" }, &output);
    largest(&output.tree);
}
