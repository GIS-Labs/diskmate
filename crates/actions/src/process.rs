//! Finding running programs, so that files they hold are not moved or
//! deleted underneath them.

use std::io;
use std::process::{Command, Stdio};

/// Which of `names` are running right now. Names are program file names
/// such as `WeChat.exe` (`.exe` may be left out); comparison ignores case.
/// Returns the matching entries of `names`, in their order.
pub fn running_processes<S: AsRef<str>>(names: &[S]) -> io::Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let running: Vec<String> = list_processes()?.iter().map(|n| normalize(n)).collect();
    let mut found: Vec<String> = Vec::new();
    for name in names {
        let name = name.as_ref();
        let key = normalize(name);
        if running.contains(&key) && !found.iter().any(|f| normalize(f) == key) {
            found.push(name.to_string());
        }
    }
    Ok(found)
}

/// Lower-case name without a trailing `.exe`.
fn normalize(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    lower
        .strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(lower)
}

#[cfg(windows)]
fn list_processes() -> io::Result<Vec<String>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new(crate::sys::system_program("tasklist.exe"))
        .args(["/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "tasklist exited with {}",
            output.status
        )));
    }
    Ok(parse_tasklist(&crate::sys::decode_console(&output.stdout)))
}

#[cfg(not(windows))]
fn list_processes() -> io::Result<Vec<String>> {
    let output = Command::new("ps")
        .args(["-A", "-o", "comm="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| l.rsplit('/').next())
        .map(str::to_string)
        .collect())
}

/// Image names from `tasklist /FO CSV /NH` output: the first quoted field
/// of each line. Other lines (such as "INFO: No tasks are running") are
/// skipped.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_tasklist(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix('"'))
        .filter_map(|rest| rest.split_once('"').map(|(name, _)| name.to_string()))
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tasklist_csv() {
        let text = "\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"\r\n\
                    \"WeChat.exe\",\"1234\",\"Console\",\"1\",\"120,000 K\"\r\n\
                    INFO: something\r\n";
        assert_eq!(
            parse_tasklist(text),
            vec!["System Idle Process".to_string(), "WeChat.exe".to_string()]
        );
    }

    #[test]
    fn names_ignore_case_and_exe() {
        assert_eq!(normalize("WeChat.EXE"), "wechat");
        assert_eq!(normalize("wechat"), "wechat");
    }

    #[cfg(windows)]
    #[test]
    fn finds_a_running_program() {
        // tasklist itself is gone by the time we look, but the test runner
        // is running.
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_str().unwrap().to_string();
        let found = running_processes(&[name.clone(), "no-such-program.exe".into()]).unwrap();
        assert_eq!(found, vec![name]);
        assert!(running_processes::<&str>(&[]).unwrap().is_empty());
    }
}
