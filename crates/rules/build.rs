use std::path::{Path, PathBuf};

/// Writes `$OUT_DIR/bundled_rules.rs`: every `*.toml` file under the
/// repository's `rules/` directory as `(relative path, contents)`, so the
/// programs carry their rules with them (see `bundled_rules`).
fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rules_dir = manifest.join("..").join("..").join("rules");
    println!("cargo:rerun-if-changed={}", rules_dir.display());

    let mut files = Vec::new();
    collect(&rules_dir, &mut files);
    files.sort();

    let mut code = String::from("&[\n");
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        let relative = file
            .strip_prefix(&rules_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        code.push_str(&format!(
            "    ({relative:?}, include_str!({:?})),\n",
            file.display().to_string()
        ));
    }
    code.push(']');

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bundled_rules.rs");
    std::fs::write(out, code).expect("cannot write bundled_rules.rs");
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect(&path, files);
        } else if path.extension().is_some_and(|e| e == "toml") {
            files.push(path);
        }
    }
}
