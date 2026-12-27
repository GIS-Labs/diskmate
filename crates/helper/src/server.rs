//! The helper process: harden, open the pipe, serve the app until idle.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use diskmate_rules::SystemEnvironment;

use crate::caller::{is_app_next_to, pipe_sddl};
use crate::policy::Policy;
use crate::protocol::{read_message, write_message, Request};
use crate::serve::{handle, Activity, IDLE_TIMEOUT};
use crate::win::{self, Connection, PipeServer};

/// How often the idle check runs.
const IDLE_CHECK: Duration = Duration::from_secs(5);

/// Gives up after this many failed connects in a row.
const MAX_ACCEPT_ERRORS: u32 = 100;

/// Prepares the process at the start of `main`: DLLs loaded from now on
/// only from System32 (DLLs the exe imports are restricted at link time,
/// see `build.rs`); System32 as the working directory; and no lookup of
/// programs in the working directory, so `cmd /C powercfg ...` cannot pick
/// up a `powercfg.exe` planted next to diskmate. `cmd.exe`, `diskpart.exe`
/// and the other Windows programs the actions start are started by full
/// path (`diskmate_actions::system_program`).
pub fn harden() {
    win::restrict_dll_search();
    if let Some(dir) = diskmate_actions::system_dir() {
        let _ = std::env::set_current_dir(dir);
    }
    std::env::set_var("NoDefaultCurrentDirectoryInExePath", "1");
}

/// Serves requests on `pipe`, which only `user` (and SYSTEM) may open,
/// until the helper has been idle for [`IDLE_TIMEOUT`]; then the process
/// exits. Returns only on errors.
pub fn run(pipe: &str, user: &str) -> io::Result<()> {
    let sddl = pipe_sddl(user)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid user SID"))?;
    let helper = std::env::current_exe()?;
    let session = win::session_of(win::current_pid())?;
    let server = PipeServer::create(pipe, &sddl)?;

    let activity = Activity::default();
    let watch = activity.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(IDLE_CHECK);
        if watch.idle_for(IDLE_TIMEOUT, Instant::now()) {
            std::process::exit(0);
        }
    });

    let policy = Policy::bundled();
    let mut errors = 0;
    loop {
        let mut conn = match server.accept() {
            Ok(conn) => conn,
            Err(err) => {
                errors += 1;
                if errors >= MAX_ACCEPT_ERRORS {
                    return Err(err);
                }
                continue;
            }
        };
        errors = 0;
        if !is_trusted(&conn, &helper, session) {
            // Not diskmate: hang up without reading anything. Does not
            // count as activity, so it cannot keep the helper alive.
            continue;
        }
        let _busy = activity.busy();
        let Ok(request) = read_message::<Request>(&mut conn) else {
            continue;
        };
        if let Request::ScanVolume {
            root,
            exclude_dirs,
            progress_ms,
        } = &request
        {
            let _ = crate::scan::serve(root, exclude_dirs, *progress_ms, |message| {
                write_message(&mut conn, message)
            });
            continue;
        }
        let response = handle(&policy, &SystemEnvironment, request);
        let _ = write_message(&mut conn, &response);
    }
}

/// Whether the client is `diskmate.exe` next to the helper, in the same
/// Windows session.
fn is_trusted(conn: &Connection<'_>, helper: &Path, session: u32) -> bool {
    let Ok(pid) = conn.client_pid() else {
        return false;
    };
    win::session_of(pid).is_ok_and(|s| s == session)
        && win::process_image(pid).is_ok_and(|image| is_app_next_to(&image, helper))
}
