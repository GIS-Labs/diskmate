//! The app's side: start the helper (one UAC prompt) and send it requests.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
use crate::protocol::{Request, Response};
#[cfg(not(windows))]
use diskmate_scan::{CancelToken, Progress, ScanOptions, ScanOutput};

/// Why the helper could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// `diskmate-helper.exe` is not next to diskmate.
    #[error("the helper {} is missing", .0.display())]
    Missing(PathBuf),
    /// The user declined the UAC prompt.
    #[error("administrator rights were not granted")]
    Declined,
    /// The helper is only available on Windows.
    #[error("the helper is only available on Windows")]
    Unsupported,
    /// The helper ended (idle timeout, crash) or never opened its pipe.
    #[error("the helper is not running")]
    NotRunning,
    /// Something other than our helper answered on the pipe.
    #[error("an unexpected program answered on the helper's pipe")]
    WrongServer,
    /// The helper speaks another protocol version.
    #[error("the helper does not match this diskmate: {0}")]
    Mismatch(String),
    #[error("talking to the helper failed: {0}")]
    Io(#[from] io::Error),
    /// A volume scan failed or was refused; see [`crate::scan`].
    #[error(transparent)]
    Scan(#[from] crate::scan::ScanFailure),
    /// The caller cancelled.
    #[error("cancelled")]
    Cancelled,
}

#[cfg(windows)]
pub use imp::Helper;

/// Whether only administrators can change the folder `app` runs from and
/// the programs diskmate trusts in it (`app` itself and
/// `diskmate-helper.exe`), as seen from this process. The helper runs as
/// administrator, so if a program without those rights could replace it,
/// the next UAC prompt would start that program instead. True for an
/// installation under Program Files; usually false for a portable copy in
/// the user's own folders.
#[cfg(windows)]
pub fn install_is_admin_only(app: &Path) -> io::Result<bool> {
    let dir = app
        .parent()
        .ok_or_else(|| io::Error::other("the program has no folder"))?;
    for path in [dir, app, &crate::caller::helper_path(app)] {
        if crate::win::may_change(path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Stand-in outside Windows.
#[cfg(not(windows))]
pub fn install_is_admin_only(_app: &Path) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
mod imp {
    use std::hash::BuildHasher;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime};

    use windows_sys::Win32::Foundation::ERROR_CANCELLED;

    use super::ClientError;
    use crate::caller::{helper_path, is_helper_next_to, pipe_name};
    use diskmate_scan::{CancelToken, Progress, ScanOptions, ScanOutput};

    use crate::protocol::{read_message, write_message, Request, Response, PROTOCOL_VERSION};
    use crate::scan::{self, Step};
    use crate::win::{self, Launched, PipeClient};

    /// How long the helper may take to open its pipe after the user
    /// accepted the UAC prompt.
    const START_TIMEOUT: Duration = Duration::from_secs(30);

    /// How long a request waits while the helper serves another one.
    const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

    /// A running helper.
    pub struct Helper {
        app: PathBuf,
        pipe: String,
        process: Launched,
    }

    impl Helper {
        /// Starts `diskmate-helper.exe` next to the running program with
        /// administrator rights. Windows shows the UAC prompt; this blocks
        /// until the user answered and the helper is ready.
        pub fn start() -> Result<Helper, ClientError> {
            let app = std::env::current_exe()?;
            Helper::start_for(&app)
        }

        /// Like [`Helper::start`] for the app at `app`.
        pub fn start_for(app: &Path) -> Result<Helper, ClientError> {
            let exe = helper_path(app);
            if !exe.is_file() {
                return Err(ClientError::Missing(exe));
            }
            // Randomly keyed by the standard library.
            let nonce = std::collections::hash_map::RandomState::new().hash_one(SystemTime::now());
            let pipe = pipe_name(win::current_pid(), nonce);
            let user = win::current_user_sid()?;
            let dir = diskmate_actions::system_dir()
                .or_else(|| exe.parent().map(Path::to_path_buf))
                .unwrap_or_default();
            let process = win::launch_elevated(&exe, &format!("--pipe {pipe} --user {user}"), &dir)
                .map_err(|e| {
                    if e.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                        ClientError::Declined
                    } else {
                        ClientError::Io(e)
                    }
                })?;
            let helper = Helper {
                app: app.to_path_buf(),
                pipe,
                process,
            };
            helper.wait_until_ready()?;
            Ok(helper)
        }

        fn wait_until_ready(&self) -> Result<(), ClientError> {
            let deadline = Instant::now() + START_TIMEOUT;
            loop {
                match self.request(&Request::Hello {
                    version: PROTOCOL_VERSION,
                }) {
                    Ok(Response::Ready { version }) if version == PROTOCOL_VERSION => return Ok(()),
                    Ok(Response::Refused { reason }) => return Err(ClientError::Mismatch(reason)),
                    Ok(other) => return Err(ClientError::Mismatch(format!("{other:?}"))),
                    Err(ClientError::NotRunning)
                        if !self.process.has_exited() && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        /// Whether the helper is still running (it exits after five idle
        /// minutes).
        pub fn is_running(&self) -> bool {
            !self.process.has_exited()
        }

        /// Sends one request and waits for the answer, for as long as the
        /// action takes.
        pub fn request(&self, request: &Request) -> Result<Response, ClientError> {
            let mut pipe = self.connect()?;
            write_message(&mut pipe, request)?;
            Ok(read_message(&mut pipe)?)
        }

        /// Asks the helper to read the master file table of the drive
        /// whose root is `options.root` and returns the directory tree.
        /// Blocks until the scan finishes; `on_progress` is called for each
        /// progress message. Cancelling closes the pipe, which stops the
        /// helper's scan.
        pub fn scan_volume(
            &self,
            options: &ScanOptions,
            cancel: &CancelToken,
            mut on_progress: impl FnMut(&Progress),
        ) -> Result<ScanOutput, ClientError> {
            let mut pipe = self.connect()?;
            write_message(&mut pipe, &scan::request(options))?;
            let mut receiver = scan::Receiver::new(&options.root);
            loop {
                if cancel.is_cancelled() {
                    return Err(ClientError::Cancelled);
                }
                match receiver.accept(read_message(&mut pipe)?)? {
                    Step::Progress(progress) => on_progress(&progress),
                    Step::More => {}
                    Step::Done(output) => return Ok(output),
                }
            }
        }

        /// Opens a connection and checks that our helper is on the other
        /// end.
        fn connect(&self) -> Result<PipeClient, ClientError> {
            let pipe = match PipeClient::connect_waiting(&self.pipe, BUSY_TIMEOUT) {
                Ok(pipe) => pipe,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ClientError::NotRunning)
                }
                Err(e) => return Err(e.into()),
            };
            // Only the process we started may answer.
            let server = pipe.server_pid()?;
            let image_ok =
                win::process_image(server).is_ok_and(|image| is_helper_next_to(&image, &self.app));
            if server != self.process.pid || !image_ok {
                return Err(ClientError::WrongServer);
            }
            Ok(pipe)
        }
    }
}

/// Stand-in outside Windows: the helper can never be started.
#[cfg(not(windows))]
pub struct Helper(());

#[cfg(not(windows))]
impl Helper {
    pub fn start() -> Result<Helper, ClientError> {
        Err(ClientError::Unsupported)
    }

    pub fn start_for(_app: &Path) -> Result<Helper, ClientError> {
        Err(ClientError::Unsupported)
    }

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn request(&self, _request: &Request) -> Result<Response, ClientError> {
        Err(ClientError::Unsupported)
    }

    pub fn scan_volume(
        &self,
        _options: &ScanOptions,
        _cancel: &CancelToken,
        _on_progress: impl FnMut(&Progress),
    ) -> Result<ScanOutput, ClientError> {
        Err(ClientError::Unsupported)
    }
}
