//! The elevated helper, `diskmate-helper.exe`: runs the actions of rules
//! that need administrator rights, so diskmate itself never has to run as
//! administrator.
//!
//! # How it starts (UAC)
//!
//! 1. The user runs a rule marked `admin = true` (Windows temporary files,
//!    DISM cleanup, `powercfg /hibernate off`, compacting a virtual disk,
//!    ...) while diskmate runs without administrator rights.
//! 2. diskmate starts `diskmate-helper.exe` from its own folder with the
//!    `runas` verb ([`Helper::start`]). Windows shows the UAC prompt once.
//!    Declined: the action fails with "administrator rights were not
//!    granted"; restarting diskmate as administrator remains available.
//! 3. The helper creates a named pipe whose name diskmate chose, and
//!    serves one request per connection.
//! 4. Further admin actions reuse the running helper without a prompt.
//!    After five minutes without a request it exits by itself
//!    ([`serve::IDLE_TIMEOUT`]); the next admin action asks again.
//!
//! # What keeps it safe
//!
//! - **Whitelist.** A request names a rule id and paths, nothing else; there
//!   is no request that carries a command line or a program. The one other
//!   request is read-only: reading the master file table of a drive for a
//!   fast scan ([`scan`]), which names only the drive root. The helper
//!   uses its own compiled-in copy of the rules, runs only rules marked
//!   `admin = true` with action `delete`, `command` or `compact-vdisk`,
//!   only on paths that rule matches on this machine, and refuses any path
//!   a forbidden rule protects ([`policy`]). Each action checks the paths
//!   again right before touching them.
//! - **Pipe access.** The pipe's security descriptor lets only SYSTEM and
//!   the account diskmate runs as open it; it rejects remote clients, has a
//!   single instance and is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so
//!   no other process can own the name first or add a second server end.
//! - **Caller check.** For every connection the helper looks up the
//!   client process: it must run in the same Windows session and be
//!   `diskmate.exe` in the helper's own folder ([`caller`]). Anyone else is
//!   disconnected before a byte is read.
//! - **Server check.** diskmate only talks to the process it started:
//!   the pipe's server process id must be the helper's, and its program
//!   `diskmate-helper.exe` next to diskmate. The helper may identify
//!   diskmate but not act as it (`SECURITY_IDENTIFICATION`).
//! - **Admin-only folder.** The installer puts diskmate and the helper in
//!   Program Files, which only administrators can change. Before starting
//!   the helper diskmate checks that ([`install_is_admin_only`]) and logs a
//!   warning when it is not so, for example for a portable copy in the
//!   user's own folders: there another program of the same user could
//!   replace the helper before the UAC prompt. It does not refuse; where to
//!   keep a portable copy is the user's choice.
//! - **No planted programs.** The helper's folder may still be user-writable
//!   (a portable copy in Downloads), so nothing is loaded from it:
//!   - `cmd.exe`, `diskpart.exe`, `taskkill.exe`, `tasklist.exe` and
//!     `Dism.exe` are started by full path from System32
//!     (`diskmate_actions::system_program`), never by bare name, which
//!     Windows would look up in the program's folder first.
//!   - DLLs the exe imports are searched in System32 only: the MSVC build
//!     links with `/DEPENDENTLOADFLAG:0x800` (`build.rs`). DLLs loaded at
//!     run time are restricted to System32 by `SetDefaultDllDirectories` at
//!     the start of `main`. A GNU-toolchain build lacks the link option.
//!   - The helper works in System32 and sets
//!     `NoDefaultCurrentDirectoryInExePath`, so `cmd /C powercfg ...` does
//!     not look in the working directory. Programs a rule's command names
//!     without a path (`powercfg`, `powershell`) are found on `PATH`,
//!     where Windows' own folders come first.
//! - **No files written as administrator.** The helper writes no logs or
//!   journal of its own; it returns what happened and diskmate records it
//!   in the journal and log in the user's data folder, as for any other
//!   action. A link planted in that folder can therefore never redirect an
//!   administrator write.
//!
//! diskmate's own process (same user, normal rights) is trusted: anything
//! that can control it could also replace the programs before the UAC
//! prompt. The whitelist limits what the helper does even then.

pub mod caller;
pub mod client;
pub mod policy;
pub mod protocol;
pub mod scan;
pub mod serve;
#[cfg(windows)]
pub mod server;
#[cfg(windows)]
pub mod win;

pub use client::{install_is_admin_only, ClientError, Helper};
pub use policy::{Approved, Policy, Refusal};
pub use protocol::{FailureKind, ProgramOutput, Request, Response, RunResult, PROTOCOL_VERSION};
pub use scan::ScanFailure;

/// Command-line arguments of `diskmate-helper.exe`:
/// `--pipe <name> --user <SID>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    /// Pipe to create, chosen by diskmate (see [`caller::pipe_name`]).
    pub pipe: String,
    /// Account allowed to open the pipe: the one diskmate runs as.
    pub user: String,
}

impl Args {
    /// Parses and checks the arguments (without the program name).
    pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Args, String> {
        let mut pipe = None;
        let mut user = None;
        let mut iter = args.iter().map(AsRef::as_ref);
        while let Some(flag) = iter.next() {
            let value = iter
                .next()
                .ok_or_else(|| format!("`{flag}` needs a value"))?;
            let slot = match flag {
                "--pipe" => &mut pipe,
                "--user" => &mut user,
                other => return Err(format!("unknown argument `{other}`")),
            };
            if slot.replace(value.to_string()).is_some() {
                return Err(format!("`{flag}` given twice"));
            }
        }
        let pipe = pipe.ok_or("`--pipe` is missing")?;
        let user = user.ok_or("`--user` is missing")?;
        if !caller::valid_pipe_name(&pipe) {
            return Err(format!("invalid pipe name `{pipe}`"));
        }
        if !caller::valid_sid(&user) {
            return Err(format!("invalid user SID `{user}`"));
        }
        Ok(Args { pipe, user })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_arguments() {
        let pipe = caller::pipe_name(42, 7);
        let args = Args::parse(&["--pipe", &pipe, "--user", "S-1-5-21-1-2-3-1001"]).unwrap();
        assert_eq!(args.pipe, pipe);
        assert_eq!(args.user, "S-1-5-21-1-2-3-1001");
    }

    #[test]
    fn refuses_bad_arguments() {
        let pipe = caller::pipe_name(42, 7);
        for args in [
            vec![],
            vec!["--pipe", pipe.as_str()],
            vec!["--pipe", pipe.as_str(), "--user"],
            vec!["--pipe", r"\\.\pipe\other", "--user", "S-1-5-18"],
            vec!["--pipe", pipe.as_str(), "--user", "S-1-5-18)(A;;GA;;;WD"],
            vec![
                "--pipe",
                pipe.as_str(),
                "--user",
                "S-1-5-18",
                "--run",
                "cmd",
            ],
            vec![
                "--pipe",
                pipe.as_str(),
                "--pipe",
                pipe.as_str(),
                "--user",
                "S-1-5-18",
            ],
        ] {
            assert!(Args::parse(&args).is_err(), "{args:?}");
        }
    }
}
