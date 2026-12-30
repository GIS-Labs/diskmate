//! The sample data of `DISKMATE_PREVIEW` (app/src/preview.rs and
//! app/src/preview_pages.rs) has an English text for every Chinese one, and
//! the English texts have no Chinese characters: every string literal with
//! Chinese in it is the first of a `(Chinese, English)` pair, as in
//! `l("下载", "Downloads")` or `("下载", "Downloads")`.

use std::path::PathBuf;

const FILES: [&str; 2] = ["src/preview.rs", "src/preview_pages.rs"];

fn read(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Chinese characters and full-width punctuation.
fn is_chinese(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{303F}'   // CJK punctuation: 。、「」
        | '\u{3400}'..='\u{9FFF}' // CJK ideographs
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}' // full-width forms: ，：（）
    )
}

/// A string literal of the source: where it starts and ends (byte
/// offsets, quotes included) and its text as written.
#[derive(Debug)]
struct Literal {
    start: usize,
    end: usize,
    text: String,
}

/// The string literals of Rust source, skipping comments and char
/// literals. Handles `"..."`, `r"..."` and `r#"..."#`.
fn literals(src: &str) -> Vec<Literal> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'\'' => {
                // A char literal ('x', '\n', '"') or a lifetime ('a).
                if bytes.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\'' {
                        i += 1;
                    }
                    i += 1;
                } else {
                    let next = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                    if bytes.get(i + 1 + next) == Some(&b'\'') {
                        i += 2 + next;
                    } else {
                        i += 1;
                    }
                }
            }
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#'))
                && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) =>
            {
                let start = i;
                let mut j = i + 1;
                while bytes[j] == b'#' {
                    j += 1;
                }
                if bytes[j] != b'"' {
                    i = j;
                    continue;
                }
                let hashes = j - i - 1;
                let close = format!("\"{}", "#".repeat(hashes));
                let body = j + 1;
                let len = src[body..].find(&close).expect("unterminated raw string");
                out.push(Literal {
                    start,
                    end: body + len + close.len(),
                    text: src[body..body + len].to_string(),
                });
                i = body + len + close.len();
            }
            b'"' => {
                let start = i;
                let mut j = i + 1;
                while bytes[j] != b'"' {
                    j += if bytes[j] == b'\\' { 2 } else { 1 };
                }
                out.push(Literal {
                    start,
                    end: j + 1,
                    text: src[i + 1..j].to_string(),
                });
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    out
}

#[test]
fn every_chinese_sample_text_has_an_english_one() {
    let mut problems = Vec::new();
    for file in FILES {
        let src = read(file);
        let lits = literals(&src);
        let line = |at: usize| src[..at].lines().count();
        let mut checked = 0;
        for (n, lit) in lits.iter().enumerate() {
            if !lit.text.chars().any(is_chinese) {
                continue;
            }
            checked += 1;
            let before = src[..lit.start].trim_end();
            let english = lits.get(n + 1);
            let pair = before.ends_with('(')
                && english.is_some_and(|en| src[lit.end..en.start].trim() == ",");
            if !pair {
                problems.push(format!(
                    "{file}:{}: {:?} is not the first of a (Chinese, English) pair",
                    line(lit.start),
                    lit.text
                ));
                continue;
            }
            let en = english.unwrap();
            if en.text.is_empty() || en.text.chars().any(is_chinese) {
                problems.push(format!(
                    "{file}:{}: the English text {:?} is empty or has Chinese in it",
                    line(en.start),
                    en.text
                ));
            }
        }
        assert!(checked > 20, "{file}: found only {checked} Chinese texts");
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_scanner_finds_pairs() {
    let src = r##"
        // "注释" is skipped
        let c = '"';
        let a = l("下载", "Downloads");
        let b = (r"D:\下载", r#"D:\Downloads"#);
    "##;
    let texts: Vec<String> = literals(src).into_iter().map(|l| l.text).collect();
    assert_eq!(
        texts,
        ["下载", "Downloads", r"D:\下载", r"D:\Downloads"].map(String::from)
    );
}
