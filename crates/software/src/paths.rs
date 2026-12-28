//! Path and name comparisons.

use std::path::{Component, Path, PathBuf};

/// Folders that hold many programs, so an install location equal to one of
/// them says nothing about one program's size: `C:\Program Files`,
/// `C:\Windows`, `%APPDATA%` and the like. Drive roots always count as
/// shared.
#[derive(Debug, Clone, Default)]
pub struct SharedDirs {
    keys: Vec<String>,
}

impl SharedDirs {
    /// The shared folders of this machine, from environment variables.
    pub fn system() -> Self {
        let mut dirs: Vec<PathBuf> = [
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "CommonProgramFiles",
            "CommonProgramFiles(x86)",
            "CommonProgramW6432",
            "SystemRoot",
            "windir",
            "ProgramData",
            "APPDATA",
            "LOCALAPPDATA",
            "USERPROFILE",
            "PUBLIC",
        ]
        .iter()
        .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
        .collect();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(Path::new(&local).join("Programs"));
        }
        if let Some(root) = std::env::var_os("SystemRoot") {
            dirs.push(Path::new(&root).join("System32"));
            dirs.push(Path::new(&root).join("SysWOW64"));
        }
        Self::from_paths(dirs)
    }

    /// Exactly these folders (plus drive roots).
    pub fn from_paths<P: AsRef<Path>>(paths: impl IntoIterator<Item = P>) -> Self {
        SharedDirs {
            keys: paths.into_iter().map(|p| path_key(p.as_ref())).collect(),
        }
    }
}

/// Whether `dir` is a drive root or one of the shared folders.
pub(crate) fn is_shared_dir(dir: &Path, shared: &SharedDirs) -> bool {
    !dir.components().any(|c| matches!(c, Component::Normal(_)))
        || shared.keys.contains(&path_key(dir))
}

/// A path in a form that compares the way Windows compares paths: `\` and
/// `/` alike, no trailing separator, ignoring case.
pub(crate) fn path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    let s = s.trim_end_matches('\\');
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// Whether `path` is `root` or lies inside it, compared component by
/// component (so `C:\App2` is not inside `C:\App`).
pub(crate) fn is_within(path: &Path, root: &Path) -> bool {
    let mut path = path.components();
    root.components().all(|r| {
        path.next()
            .is_some_and(|p| names_equal(r.as_os_str(), p.as_os_str()))
    })
}

fn names_equal(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Lower-case letters and digits of `s` only: `Battle.net` → `battlenet`,
/// `JetBrains s.r.o.` → `jetbrainssro`. Non-Latin letters are kept.
pub(crate) fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of `s`, squashed, without company-form words such as `Inc`
/// or `GmbH`.
pub(crate) fn words(s: &str) -> Vec<String> {
    const COMPANY_FORMS: &[&str] = &[
        "inc",
        "ltd",
        "llc",
        "lp",
        "co",
        "corp",
        "corporation",
        "company",
        "gmbh",
        "ag",
        "sa",
        "sro",
        "srl",
        "bv",
        "nv",
        "ab",
        "oy",
        "kk",
        "plc",
        "pty",
        "limited",
        "the",
        "and",
        "for",
        "x64",
        "x86",
        "64bit",
        "32bit",
    ];
    s.split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '(' | ')' | ',' | '/' | '\\'))
        .map(squash)
        .filter(|w| !w.is_empty() && !COMPANY_FORMS.contains(&w.as_str()))
        .collect()
}

/// Whether a folder name matches what is known about installed programs:
/// it equals one of the `exact` names, one of its words of four or more
/// letters does, or it contains (or is contained in) one of the full
/// `names`, when the shorter side has at least four letters.
pub(crate) fn names_match_folder(
    folder: &str,
    exact: &std::collections::HashSet<String>,
    names: &[String],
) -> bool {
    let squashed = squash(folder);
    if squashed.is_empty() || exact.contains(&squashed) {
        return true;
    }
    let folder_words = words(folder);
    if folder_words
        .iter()
        .any(|w| w.chars().count() >= 4 && exact.contains(w))
        || (!folder_words.is_empty() && exact.contains(&folder_words.concat()))
    {
        return true;
    }
    let len = squashed.chars().count();
    names.iter().any(|name| {
        (len >= 4 && name.contains(&squashed))
            || (name.chars().count() >= 4 && squashed.contains(name.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_paths_like_windows() {
        if cfg!(windows) {
            assert_eq!(
                path_key(Path::new(r"C:\Program Files\")),
                r"c:\program files"
            );
            assert!(is_within(Path::new(r"c:\APP\bin"), Path::new(r"C:\App")));
        }
        assert!(is_within(Path::new("/a/b"), Path::new("/a")));
        assert!(!is_within(Path::new("/a2/b"), Path::new("/a")));
        assert!(!is_within(Path::new("/a"), Path::new("/a/b")));
    }

    #[test]
    fn spots_shared_folders() {
        let shared = SharedDirs::from_paths([r"C:\Program Files"]);
        assert!(is_shared_dir(Path::new(r"C:\Program Files\"), &shared));
        assert!(!is_shared_dir(Path::new(r"C:\Program Files\App"), &shared));
        if cfg!(windows) {
            assert!(is_shared_dir(Path::new(r"D:\"), &shared));
            assert!(is_shared_dir(Path::new(r"c:\program files"), &shared));
        }
        assert!(is_shared_dir(Path::new("/"), &shared));
    }

    #[test]
    fn squashes_names_and_words() {
        assert_eq!(squash("Battle.net"), "battlenet");
        assert_eq!(squash("微信 WeChat"), "微信wechat");
        assert_eq!(words("JetBrains s.r.o."), ["jetbrains"]);
        assert_eq!(words("Google LLC"), ["google"]);
        assert_eq!(
            words("Tencent Technology(Shenzhen) Company Limited"),
            ["tencent", "technology", "shenzhen"]
        );
    }
}
