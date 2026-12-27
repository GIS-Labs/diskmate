//! The elevated helper (`diskmate-helper.exe`) as the app uses it: started
//! the first time an action needs administrator rights (one UAC prompt),
//! then shared by every later action until it exits after five idle
//! minutes. See the `diskmate_helper` crate for the security design.
//!
//! This is the interface the new UI's authorization entry (GT-172) hooks
//! into: [`Shared::ensure`](crate::exec::Elevator::ensure) asks for the
//! rights up front, [`is_running`] tells whether they are granted right now.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use diskmate_helper::{ClientError, Helper, Request, Response};

use crate::exec::Elevator;

/// The running helper. The lock is held only to look it up or start it,
/// never during a request, which can take as long as DISM does.
static HELPER: Mutex<Option<Arc<Helper>>> = Mutex::new(None);

fn slot() -> MutexGuard<'static, Option<Arc<Helper>>> {
    HELPER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The helper, if one is running.
fn current() -> Option<Arc<Helper>> {
    slot().as_ref().filter(|h| h.is_running()).cloned()
}

/// The running helper, started first if needed (UAC prompt). Holding the
/// lock while starting keeps two actions from prompting twice.
fn start() -> Result<Arc<Helper>, ClientError> {
    let mut slot = slot();
    if let Some(helper) = slot.as_ref().filter(|h| h.is_running()) {
        return Ok(helper.clone());
    }
    *slot = None;
    tracing::info!("starting the elevated helper");
    let helper = Arc::new(Helper::start()?);
    *slot = Some(helper.clone());
    Ok(helper)
}

/// Whether a helper is running, so admin actions run without another
/// prompt.
pub fn is_running() -> bool {
    current().is_some()
}

/// Sends `request` to the helper if one is running; `None` otherwise. Never
/// shows a UAC prompt, so it suits background work such as the scan.
pub fn request_if_running(request: &Request) -> Option<Result<Response, ClientError>> {
    current().map(|helper| helper.request(request))
}

/// The helper shared by the whole app.
pub struct Shared;

impl Elevator for Shared {
    fn ensure(&self) -> Result<(), ClientError> {
        start().map(|_| ())
    }

    /// If the helper went idle and exited since [`Shared::ensure`], it is
    /// started once more.
    fn run(&self, rule: &str, paths: &[PathBuf]) -> Result<Response, ClientError> {
        let request = Request::Run {
            rule: rule.to_string(),
            paths: paths.to_vec(),
        };
        match start()?.request(&request) {
            Err(ClientError::NotRunning) => start()?.request(&request),
            other => other,
        }
    }
}
