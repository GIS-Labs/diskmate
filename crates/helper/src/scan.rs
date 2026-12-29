//! Fast scans for diskmate: reading a volume's master file table needs
//! administrator rights, so the helper reads it and sends the directory
//! tree back.
//!
//! This is read-only: the request names a drive root and directories to
//! leave out, nothing else. The answer contains the names and sizes of the
//! volume's directories, including ones the user's account could not list
//! itself; the user granted administrator rights to start the helper, so
//! they could read them anyway.
//!
//! On the pipe the answer is a sequence of messages: [`Response::ScanProgress`]
//! while the MFT is read, the tree in [`Response::ScanNodes`] pieces of at
//! most [`NODES_PER_MESSAGE`] directories, then [`Response::ScanFinished`].
//! diskmate cancels by closing the pipe; the helper notices when it cannot
//! send the next message and stops.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use diskmate_scan::mft::{self, MftError};
use diskmate_scan::{
    CancelToken, DirTree, KindSizes, NodeId, Progress, ScanOptions, ScanOutput, Skipped, Usage,
};

use crate::protocol::{FailureKind, Request, Response, WireNode, WireUsage};

/// Directories per [`Response::ScanNodes`] message. Names are at most 255
/// UTF-16 units, so a message stays well below
/// [`MAX_MESSAGE`](crate::protocol::MAX_MESSAGE).
pub const NODES_PER_MESSAGE: usize = 5_000;

/// Progress is sent at most 20 times a second.
pub const MIN_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// The request for scanning `options.root`.
pub fn request(options: &ScanOptions) -> Request {
    Request::ScanVolume {
        root: options.root.clone(),
        exclude_dirs: options.exclude_dirs.clone(),
        progress_ms: options.progress_interval.as_millis() as u64,
    }
}

/// Answers a [`Request::ScanVolume`] by passing each message to `send`.
/// Stops early (and cancels the scan) when `send` fails.
pub fn serve(
    root: &Path,
    exclude_dirs: &[PathBuf],
    progress_ms: u64,
    mut send: impl FnMut(&Response) -> io::Result<()>,
) -> io::Result<()> {
    if mft::drive_letter(root).is_none() {
        return send(&Response::Refused {
            reason: format!("{} is not the root of a drive", root.display()),
        });
    }
    let mut options = ScanOptions::new(root);
    options.exclude_dirs = exclude_dirs.to_vec();
    options.progress_interval = Duration::from_millis(progress_ms).max(MIN_PROGRESS_INTERVAL);
    let cancel = CancelToken::new();
    let mut send_error = None;
    let result = mft::scan(&options, &cancel, |p| {
        if send_error.is_some() {
            return;
        }
        if let Err(err) = send(&progress_message(p)) {
            send_error = Some(err);
            cancel.cancel();
        }
    });
    if let Some(err) = send_error {
        return Err(err);
    }
    match result {
        Ok(output) => {
            for message in messages(&output) {
                send(&message)?;
            }
            Ok(())
        }
        Err(err) => send(&failure(&err)),
    }
}

fn progress_message(p: &Progress) -> Response {
    Response::ScanProgress {
        files: p.files,
        dirs: p.dirs,
        logical: p.logical,
        allocated: p.allocated,
    }
}

fn failure(err: &MftError) -> Response {
    Response::Failed {
        kind: match err {
            MftError::NeedsAdmin => FailureKind::NeedsAdmin,
            _ => FailureKind::Other,
        },
        message: err.to_string(),
    }
}

fn wire(usage: &Usage) -> WireUsage {
    WireUsage(usage.files, usage.logical, usage.allocated)
}

fn usage(wire: &WireUsage) -> Usage {
    Usage {
        files: wire.0,
        logical: wire.1,
        allocated: wire.2,
    }
}

/// The tree of a finished scan as messages: node pieces, then the end.
pub fn messages(output: &ScanOutput) -> Vec<Response> {
    let tree = &output.tree;
    let nodes = tree.nodes();
    let ids: Vec<NodeId> = tree.ids().skip(1).collect();
    let mut messages: Vec<Response> = ids
        .chunks(NODES_PER_MESSAGE)
        .map(|chunk| Response::ScanNodes {
            nodes: chunk
                .iter()
                .map(|&id| {
                    let node = tree.node(id);
                    WireNode(
                        node.parent.map_or(0, |p| p.index() as u32),
                        node.name.to_string_lossy().into_owned(),
                        wire(&node.own),
                        tree.kinds(id).to_pairs(),
                    )
                })
                .collect(),
        })
        .collect();
    messages.push(Response::ScanFinished {
        root: wire(&nodes[0].own),
        root_kinds: tree.kinds(tree.root()).to_pairs(),
        skipped: output
            .skipped
            .iter()
            .map(|s| (s.path.clone(), s.reason.clone()))
            .collect(),
        elapsed_ms: output.elapsed.as_millis() as u64,
    });
    messages
}

/// What a received message means.
#[derive(Debug)]
pub enum Step {
    /// Progress to show.
    Progress(Progress),
    /// Part of the tree; more follows.
    More,
    /// The finished scan.
    Done(ScanOutput),
}

/// Why a scan through the helper failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScanFailure {
    /// The helper refused or could not read the MFT.
    #[error("{0}")]
    Helper(String),
    /// The helper sent something that is not part of a scan answer.
    #[error("unexpected answer from the helper: {0}")]
    Unexpected(String),
}

/// Puts the tree back together on diskmate's side.
#[derive(Debug)]
pub struct Receiver {
    root: PathBuf,
    nodes: Vec<(usize, OsString, Usage)>,
    /// Space by kind of each node in `nodes`.
    kinds: Vec<KindSizes>,
    progress: Progress,
}

impl Receiver {
    /// Receives the scan of `root`.
    pub fn new(root: &Path) -> Self {
        Receiver {
            root: root.to_path_buf(),
            nodes: Vec::new(),
            kinds: Vec::new(),
            progress: Progress {
                current_dir: root.to_path_buf(),
                ..Progress::default()
            },
        }
    }

    /// Takes the next message.
    pub fn accept(&mut self, message: Response) -> Result<Step, ScanFailure> {
        match message {
            Response::ScanProgress {
                files,
                dirs,
                logical,
                allocated,
            } => {
                self.progress.files = files;
                self.progress.dirs = dirs;
                self.progress.logical = logical;
                self.progress.allocated = allocated;
                Ok(Step::Progress(self.progress.clone()))
            }
            Response::ScanNodes { nodes } => {
                for WireNode(parent, name, own, kinds) in nodes {
                    self.nodes.push((parent as usize, name.into(), usage(&own)));
                    self.kinds.push(KindSizes::from_pairs(&kinds));
                }
                Ok(Step::More)
            }
            Response::ScanFinished {
                root,
                root_kinds,
                skipped,
                elapsed_ms,
            } => {
                let nodes = std::mem::take(&mut self.nodes);
                let mut tree = DirTree::from_nodes(&self.root, usage(&root), nodes)
                    .map_err(|e| ScanFailure::Unexpected(e.to_string()))?;
                let kinds = std::mem::take(&mut self.kinds);
                let ids: Vec<NodeId> = tree.ids().collect();
                tree.set_kinds(tree.root(), KindSizes::from_pairs(&root_kinds));
                for (id, kinds) in ids.into_iter().skip(1).zip(kinds) {
                    tree.set_kinds(id, kinds);
                }
                Ok(Step::Done(ScanOutput {
                    tree,
                    skipped: skipped
                        .into_iter()
                        .map(|(path, reason)| Skipped { path, reason })
                        .collect(),
                    elapsed: Duration::from_millis(elapsed_ms),
                }))
            }
            Response::Refused { reason } => Err(ScanFailure::Helper(reason)),
            Response::Failed { message, .. } => Err(ScanFailure::Helper(message)),
            other => Err(ScanFailure::Unexpected(format!("{other:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with more directories than fit in one message.
    fn big_output() -> ScanOutput {
        let root = Path::new(r"C:\");
        let mut nodes = Vec::new();
        for i in 0..(NODES_PER_MESSAGE + 10) {
            // A chain of ten levels, then siblings.
            let parent = if i < 10 { i } else { 10 };
            nodes.push((
                parent,
                OsString::from(format!("dir {i}")),
                Usage {
                    files: 1,
                    logical: i as u64,
                    allocated: 4096,
                },
            ));
        }
        let own = Usage {
            files: 2,
            logical: 7,
            allocated: 8192,
        };
        let mut tree = DirTree::from_nodes(root, own, nodes).unwrap();
        let ids: Vec<NodeId> = tree.ids().collect();
        for (i, id) in ids.into_iter().enumerate() {
            let mut kinds = KindSizes::default();
            kinds.add(diskmate_scan::FileKind::ALL[i % 9], 4096);
            if i % 3 == 0 {
                kinds.add(diskmate_scan::FileKind::Video, 8192);
            }
            tree.set_kinds(id, kinds);
        }
        ScanOutput {
            tree,
            skipped: vec![Skipped {
                path: root.to_path_buf(),
                reason: "3 MFT records could not be read".into(),
            }],
            elapsed: Duration::from_millis(1234),
        }
    }

    #[test]
    fn trees_survive_the_pipe() {
        let output = big_output();
        let messages = messages(&output);
        assert_eq!(messages.len(), 3, "two pieces and the end");

        let mut receiver = Receiver::new(&output.tree.path(output.tree.root()));
        let mut done = None;
        for message in messages {
            // Through the wire format, as on the pipe.
            let mut buf = Vec::new();
            crate::protocol::write_message(&mut buf, &message).unwrap();
            let message: Response = crate::protocol::read_message(buf.as_slice()).unwrap();
            if let Step::Done(output) = receiver.accept(message).unwrap() {
                done = Some(output);
            }
        }
        let back = done.unwrap();
        assert_eq!(back.tree.len(), output.tree.len());
        for (a, b) in back.tree.nodes().iter().zip(output.tree.nodes()) {
            assert_eq!(
                (&a.name, a.parent, a.own, a.total),
                (&b.name, b.parent, b.own, b.total)
            );
        }
        for id in output.tree.ids() {
            assert_eq!(back.tree.kinds(id), output.tree.kinds(id));
        }
        assert!(!back.tree.kinds(back.tree.root()).is_empty());
        assert_eq!(back.skipped, output.skipped);
        assert_eq!(back.elapsed, output.elapsed);
    }

    #[test]
    fn progress_and_failures_are_passed_on() {
        let mut receiver = Receiver::new(Path::new(r"C:\"));
        match receiver
            .accept(Response::ScanProgress {
                files: 10,
                dirs: 2,
                logical: 99,
                allocated: 4096,
            })
            .unwrap()
        {
            Step::Progress(p) => assert_eq!((p.files, p.dirs, p.logical), (10, 2, 99)),
            other => panic!("{other:?}"),
        }
        let err = receiver
            .accept(Response::Failed {
                kind: FailureKind::Other,
                message: "the volume is not NTFS".into(),
            })
            .unwrap_err();
        assert_eq!(err, ScanFailure::Helper("the volume is not NTFS".into()));
        assert!(matches!(
            receiver.accept(Response::Ready { version: 2 }),
            Err(ScanFailure::Unexpected(_))
        ));
    }

    #[test]
    fn broken_trees_are_rejected() {
        let mut receiver = Receiver::new(Path::new(r"C:\"));
        receiver
            .accept(Response::ScanNodes {
                nodes: vec![WireNode(
                    5,
                    "orphan".into(),
                    WireUsage::default(),
                    Vec::new(),
                )],
            })
            .unwrap();
        let err = receiver
            .accept(Response::ScanFinished {
                root: WireUsage::default(),
                root_kinds: Vec::new(),
                skipped: vec![],
                elapsed_ms: 0,
            })
            .unwrap_err();
        assert!(matches!(err, ScanFailure::Unexpected(_)));
    }

    #[test]
    fn only_drive_roots_are_scanned() {
        let mut sent = Vec::new();
        serve(Path::new(r"C:\Windows"), &[], 100, |m| {
            sent.push(m.clone());
            Ok(())
        })
        .unwrap();
        assert!(
            matches!(sent.as_slice(), [Response::Refused { .. }]),
            "{sent:?}"
        );
    }

    #[test]
    fn requests_carry_the_options() {
        let mut options = ScanOptions::new(r"D:\");
        options.exclude_dirs = vec![PathBuf::from(r"D:\skip")];
        options.progress_interval = Duration::from_millis(150);
        assert_eq!(
            request(&options),
            Request::ScanVolume {
                root: PathBuf::from(r"D:\"),
                exclude_dirs: vec![PathBuf::from(r"D:\skip")],
                progress_ms: 150,
            }
        );
    }
}
