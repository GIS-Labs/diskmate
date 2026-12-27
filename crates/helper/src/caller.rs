//! Who may talk to whom: the checks on both ends of the pipe that need no
//! Windows calls, so they are tested on every platform.

use std::path::{Component, Path, PathBuf};

/// File name of the app, the only program the helper serves.
pub const APP_EXE: &str = "diskmate.exe";

/// File name of the helper, next to the app.
pub const HELPER_EXE: &str = "diskmate-helper.exe";

/// Prefix of the helper's pipe names.
pub const PIPE_PREFIX: &str = r"\\.\pipe\diskmate-helper-";

/// Whether `client` (the full path of the program on the other end of the
/// pipe) is `diskmate.exe` in the same directory as `helper` (the helper's
/// own path). Case and `/` versus `\` do not matter; a `\\?\` prefix is
/// ignored.
pub fn is_app_next_to(client: &Path, helper: &Path) -> bool {
    let (Some(client_dir), Some(name), Some(helper_dir)) =
        (client.parent(), client.file_name(), helper.parent())
    else {
        return false;
    };
    name.to_string_lossy().eq_ignore_ascii_case(APP_EXE)
        && client.is_absolute()
        && helper.is_absolute()
        && same_path(client_dir, helper_dir)
}

/// Whether `server` (the program that owns the pipe) is the helper next to
/// `app`. Used by the app before it sends anything.
pub fn is_helper_next_to(server: &Path, app: &Path) -> bool {
    let (Some(server_dir), Some(name), Some(app_dir)) =
        (server.parent(), server.file_name(), app.parent())
    else {
        return false;
    };
    name.to_string_lossy().eq_ignore_ascii_case(HELPER_EXE)
        && server.is_absolute()
        && same_path(server_dir, app_dir)
}

/// The helper's path for the app at `app`.
pub fn helper_path(app: &Path) -> PathBuf {
    app.with_file_name(HELPER_EXE)
}

fn same_path(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

fn key(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy().replace('/', "\\");
    let text = text
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| text.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or(text);
    let mut parts: Vec<String> = text
        .split(['\\', '/'])
        .filter(|p| !p.is_empty() && *p != ".")
        .map(str::to_lowercase)
        .collect();
    // `..` never names the same directory as a path without it.
    if Path::new(&text)
        .components()
        .any(|c| c == Component::ParentDir)
    {
        parts.push("\0..".into());
    }
    parts
}

/// A pipe name for the helper started by process `pid`. `nonce` makes it
/// hard to guess; the name is not a secret (both ends check who is on the
/// other side), it only avoids collisions.
pub fn pipe_name(pid: u32, nonce: u64) -> String {
    format!("{PIPE_PREFIX}{pid}-{nonce:016x}")
}

/// Whether `name` looks like a name from [`pipe_name`]. The helper refuses
/// any other name, so it cannot be pointed at someone else's pipe.
pub fn valid_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    })
}

/// Whether `sid` is a SID in string form (`S-1-5-21-...`). The helper puts
/// it into the pipe's security descriptor, so anything else is refused.
pub fn valid_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    sid.len() <= 184
        && parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 10 && p.chars().all(|c| c.is_ascii_digit()))
}

/// The pipe's security descriptor in SDDL: full access for SYSTEM, read and
/// write for `user` (the account diskmate runs as), nobody else. Without
/// an entry for them, other users, and the Administrators group as such,
/// cannot open the pipe. `D:P` keeps inherited entries out.
pub fn pipe_sddl(user: &str) -> Option<String> {
    valid_sid(user).then(|| format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{user})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[cfg(windows)]
    const DIR: &str = r"C:\Users\me\Downloads\diskmate";
    #[cfg(not(windows))]
    const DIR: &str = "/home/me/diskmate";

    fn at(name: &str) -> PathBuf {
        Path::new(DIR).join(name)
    }

    #[test]
    fn only_the_app_next_to_the_helper_is_a_valid_caller() {
        let helper = at(HELPER_EXE);
        assert!(is_app_next_to(&at("diskmate.exe"), &helper));
        assert!(is_app_next_to(&at("DiskMate.EXE"), &helper));

        // Another program in the same folder.
        assert!(!is_app_next_to(&at("evil.exe"), &helper));
        assert!(!is_app_next_to(&at("diskmate.exe.exe"), &helper));
        assert!(!is_app_next_to(&at("diskmate-helper.exe"), &helper));
        // diskmate.exe somewhere else.
        assert!(!is_app_next_to(&at("sub").join("diskmate.exe"), &helper));
        assert!(!is_app_next_to(
            &Path::new(DIR).parent().unwrap().join("diskmate.exe"),
            &helper
        ));
        assert!(!is_app_next_to(
            &Path::new(&format!("{DIR}-copy")).join("diskmate.exe"),
            &helper
        ));
        // Relative or empty paths.
        assert!(!is_app_next_to(&p("diskmate.exe"), &helper));
        assert!(!is_app_next_to(&p(""), &helper));
        // `..` tricks.
        assert!(!is_app_next_to(
            &at("sub").join("..").join("diskmate.exe"),
            &helper
        ));
    }

    #[cfg(windows)]
    #[test]
    fn caller_paths_ignore_case_separators_and_long_path_prefix() {
        let helper = p(r"C:\Users\me\Downloads\diskmate\diskmate-helper.exe");
        assert!(is_app_next_to(
            &p(r"c:/users/ME/downloads/DISKMATE/diskmate.exe"),
            &helper
        ));
        assert!(is_app_next_to(
            &p(r"\\?\C:\Users\me\Downloads\diskmate\diskmate.exe"),
            &helper
        ));
        assert!(!is_app_next_to(
            &p(r"D:\Users\me\Downloads\diskmate\diskmate.exe"),
            &helper
        ));
    }

    #[test]
    fn only_the_helper_next_to_the_app_is_a_valid_server() {
        let app = at(APP_EXE);
        assert!(is_helper_next_to(&at("diskmate-helper.exe"), &app));
        assert!(!is_helper_next_to(&at("diskmate.exe"), &app));
        assert!(!is_helper_next_to(&at("x").join(HELPER_EXE), &app));
        assert_eq!(helper_path(&app), at(HELPER_EXE));
    }

    #[test]
    fn pipe_names() {
        let name = pipe_name(1234, 0xdead_beef);
        assert_eq!(name, r"\\.\pipe\diskmate-helper-1234-00000000deadbeef");
        assert!(valid_pipe_name(&name));
        for bad in [
            r"\\.\pipe\diskmate-helper-",
            r"\\.\pipe\other",
            r"\\server\pipe\diskmate-helper-1",
            r"\\.\pipe\diskmate-helper-1\..\x",
            r"\\.\pipe\diskmate-helper-1 x",
            "diskmate-helper-1",
        ] {
            assert!(!valid_pipe_name(bad), "{bad}");
        }
    }

    #[test]
    fn sids() {
        for good in ["S-1-5-18", "S-1-5-21-1004336348-1177238915-682003330-1001"] {
            assert!(valid_sid(good), "{good}");
        }
        for bad in [
            "",
            "S-1-",
            "S-1-5",
            "S-1-5-",
            "S-1-5--1",
            "S-1-5-21)(A;;GA;;;WD",
            "S-1-5-x",
            "WD",
            "s-1-5-18",
        ] {
            assert!(!valid_sid(bad), "{bad}");
        }
    }

    #[test]
    fn sddl_grants_only_system_and_the_user() {
        assert_eq!(
            pipe_sddl("S-1-5-21-1-2-3-1001").as_deref(),
            Some("D:P(A;;GA;;;SY)(A;;GRGW;;;S-1-5-21-1-2-3-1001)")
        );
        // No way to smuggle another entry in.
        assert_eq!(pipe_sddl("S-1-5-18)(A;;GA;;;WD"), None);
    }
}
