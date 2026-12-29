//! Messages between diskmate and the helper.
//!
//! Every message is one JSON document preceded by its length (4 bytes,
//! little-endian). Each pipe connection carries exactly one request and its
//! response; a [`Request::ScanVolume`] is answered by a sequence of
//! messages (see [`crate::scan`]). Messages larger than [`MAX_MESSAGE`] are refused, so a broken
//! or hostile peer cannot make the other side allocate without bound.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use diskmate_journal::{Action, Details};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Bumped whenever a message changes shape. diskmate and the helper ship
/// together, so they only ever talk to the same version.
pub const PROTOCOL_VERSION: u32 = 3;

/// Largest message either side accepts, in bytes.
pub const MAX_MESSAGE: usize = 16 << 20;

/// What diskmate asks the helper to do. There is deliberately no request
/// that carries a command line, a program or an action: the helper takes
/// those from its own copy of the rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Request {
    /// First request after the start: checks that both sides speak the
    /// same protocol.
    Hello { version: u32 },
    /// Run the action of rule `rule` on `paths`. Every path must be one the
    /// rule matches on this machine.
    Run { rule: String, paths: Vec<PathBuf> },
    /// Run DISM's component store analysis
    /// (`Dism /Online /English /Cleanup-Image /AnalyzeComponentStore`).
    AnalyzeComponentStore,
    /// Read the master file table of the NTFS volume whose root is `root`
    /// (`C:\`) and send back its directory tree with sizes, leaving out
    /// `exclude_dirs`. Read-only. Answered by [`Response::ScanProgress`]
    /// messages, the tree in [`Response::ScanNodes`] pieces and a final
    /// [`Response::ScanFinished`]; or by `Refused` / `Failed`.
    ScanVolume {
        root: PathBuf,
        exclude_dirs: Vec<PathBuf>,
        /// Minimum time between two progress messages.
        progress_ms: u64,
    },
}

/// The helper's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum Response {
    /// Answer to [`Request::Hello`].
    Ready { version: u32 },
    /// The action ran (it may still have skipped files or a command may
    /// have failed; see [`RunResult`]).
    Done(Box<RunResult>),
    /// Output of the component store analysis.
    Analysis(ProgramOutput),
    /// The request is not allowed. Nothing was touched.
    Refused { reason: String },
    /// The action was allowed but could not run.
    Failed { kind: FailureKind, message: String },
    /// A volume scan is under way.
    ScanProgress {
        files: u64,
        dirs: u64,
        logical: u64,
        allocated: u64,
    },
    /// The next directories of the scanned tree, in depth-first pre-order,
    /// numbered on from the root (node 0) across all pieces.
    ScanNodes { nodes: Vec<WireNode> },
    /// The scan is complete; `root` holds the files directly in the root.
    ScanFinished {
        root: WireUsage,
        /// The root's own files by kind, as in [`WireNode`].
        #[serde(default)]
        root_kinds: WireKinds,
        skipped: Vec<(PathBuf, String)>,
        elapsed_ms: u64,
    },
}

/// One directory of a scanned tree: parent node, name, the files directly
/// inside it, and their space by kind. Sent as a JSON array to keep
/// messages small.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireNode(
    pub u32,
    pub String,
    pub WireUsage,
    #[serde(default)] pub WireKinds,
);

/// Space of files by kind: `(kind index, KiB)` for the kinds present (see
/// `diskmate_scan::KindSizes`).
pub type WireKinds = Vec<(u8, u32)>;

/// Files, logical bytes and on-disk bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireUsage(pub u64, pub u64, pub u64);

/// What an action the helper ran did. diskmate writes it to its journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    /// The action as it is recorded in the journal.
    pub action: Action,
    /// Bytes the action was expected to free before it ran.
    pub size: u64,
    pub details: Details,
    /// Set when the action ran but did not succeed (a command's exit code
    /// or timeout); recorded as the journal entry's error.
    pub error: Option<String>,
    /// Last non-empty line a command printed, for the message to the user.
    pub output_tail: Option<String>,
}

/// Output of a program the helper ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramOutput {
    /// Exit code; `None` when it timed out.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Why an allowed action could not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// A path is protected by a forbidden rule.
    Forbidden,
    /// A path can never be acted on (relative, `..`, a drive root).
    UnsafePath,
    /// A file is open in another program.
    InUse,
    /// Programs that use the files are running.
    ProcessesRunning,
    /// The helper itself is not running with administrator rights.
    NeedsAdmin,
    /// Anything else.
    Other,
}

/// Writes one message.
pub fn write_message<T: Serialize>(mut out: impl Write, message: &T) -> io::Result<()> {
    let body = serde_json::to_vec(message).map_err(io::Error::other)?;
    if body.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let len = u32::try_from(body.len()).expect("MAX_MESSAGE fits in u32");
    out.write_all(&len.to_le_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

/// Reads one message.
pub fn read_message<T: DeserializeOwned>(mut input: impl Read) -> io::Result<T> {
    let mut len = [0u8; 4];
    input.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {len} bytes is too large"),
        ));
    }
    let mut body = vec![0u8; len];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let requests = [
            Request::Hello {
                version: PROTOCOL_VERSION,
            },
            Request::Run {
                rule: "windows-temp".into(),
                paths: vec![PathBuf::from(r"C:\Windows\Temp\a")],
            },
            Request::AnalyzeComponentStore,
            Request::ScanVolume {
                root: PathBuf::from(r"C:\"),
                exclude_dirs: vec![PathBuf::from(r"C:\Big")],
                progress_ms: 100,
            },
        ];
        for request in requests {
            let mut buf = Vec::new();
            write_message(&mut buf, &request).unwrap();
            let back: Request = read_message(buf.as_slice()).unwrap();
            assert_eq!(back, request);
        }

        let response = Response::Done(Box::new(RunResult {
            action: Action::DeletePermanently,
            size: 10,
            details: Details {
                freed: 7,
                ..Details::default()
            },
            error: None,
            output_tail: None,
        }));
        let mut buf = Vec::new();
        write_message(&mut buf, &response).unwrap();
        let back: Response = read_message(buf.as_slice()).unwrap();
        assert_eq!(back, response);
    }

    #[test]
    fn requests_with_a_command_are_not_understood() {
        let json = br#"{"op":"run-command","line":"cmd /c del C:\\x"}"#;
        let mut buf = (json.len() as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(json);
        assert!(read_message::<Request>(buf.as_slice()).is_err());
    }

    #[test]
    fn oversized_messages_are_refused() {
        let buf = (MAX_MESSAGE as u32 + 1).to_le_bytes();
        let err = read_message::<Request>(buf.as_slice()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn truncated_messages_fail() {
        let mut buf = Vec::new();
        write_message(&mut buf, &Request::AnalyzeComponentStore).unwrap();
        buf.pop();
        assert!(read_message::<Request>(buf.as_slice()).is_err());
    }
}
