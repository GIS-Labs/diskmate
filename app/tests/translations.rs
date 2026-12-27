//! Every `@tr()` string in the UI has a Chinese translation, and the
//! translation file has no stale entries.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn read(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `.slint` files of the UI, relative to the crate.
fn slint_files() -> Vec<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".slint"))
        .map(|name| format!("ui/{name}"))
        .collect();
    files.sort();
    assert!(files.len() > 1, "found only {files:?}");
    files
}

/// The first string literal of every `@tr(...)` call.
fn ui_strings(slint: &str) -> BTreeSet<String> {
    slint
        .split("@tr(\"")
        .skip(1)
        .map(|rest| take_literal(rest).0)
        .collect()
}

/// Reads a quoted literal up to the closing `"`, keeping escapes as written.
fn take_literal(text: &str) -> (String, &str) {
    let mut out = String::new();
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                if let Some((_, next)) = chars.next() {
                    out.push(next);
                }
            }
            '"' => return (out, &text[i + 1..]),
            _ => out.push(c),
        }
    }
    panic!("unterminated string: {text}");
}

/// `(msgid, msgstr)` pairs of a `.po` file (single-line entries only).
fn po_entries(po: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut id = None;
    for line in po.lines() {
        if let Some(rest) = line.strip_prefix("msgid \"") {
            id = Some(take_literal(rest).0);
        } else if let Some(rest) = line.strip_prefix("msgstr \"") {
            if let Some(id) = id.take() {
                entries.push((id, take_literal(rest).0));
            }
        }
    }
    entries
}

#[test]
fn chinese_translation_is_complete() {
    let ui: BTreeSet<String> = slint_files()
        .iter()
        .flat_map(|path| ui_strings(&read(path)))
        .collect();
    assert!(ui.len() > 20, "found only {} strings", ui.len());
    let entries: Vec<_> = po_entries(&read("lang/zh_CN/LC_MESSAGES/diskmate.po"))
        .into_iter()
        .filter(|(id, _)| !id.is_empty())
        .collect();

    let translated: BTreeSet<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let missing: Vec<_> = ui.difference(&translated).collect();
    let stale: Vec<_> = translated.difference(&ui).collect();
    assert!(missing.is_empty(), "untranslated: {missing:#?}");
    assert!(stale.is_empty(), "not used in the UI: {stale:#?}");
    assert_eq!(entries.len(), translated.len(), "duplicate msgid");

    for (id, text) in &entries {
        assert!(!text.is_empty(), "empty translation for {id:?}");
        assert_eq!(
            id.matches("{}").count(),
            text.matches("{}").count(),
            "placeholders differ for {id:?}"
        );
    }
}
