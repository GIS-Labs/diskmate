//! Operation journal and undo.
//!
//! Every action diskmate runs gets one record (an [`Entry`]) in the journal
//! directory, `%LOCALAPPDATA%/diskmate/journal/` by default: one JSON file
//! per operation with the time, rule, paths, size, action and result.
//!
//! **Write-ahead.** The record is written with [`Status::Running`] *before*
//! the action starts and rewritten when it ends. If diskmate crashes in
//! between, the file stays `Running`; any later process reads it as
//! [`Status::Interrupted`], so the user can see which operation did not
//! finish and check its paths. Each write goes to a temporary file that is
//! then renamed over the record, so a crash never leaves half a record.
//! When the record cannot be written, the action is not run.
//!
//! **Undo.** Recycle-bin deletions are undone by restoring the items from
//! the recycle bin; migrations by removing the junction and moving the files
//! back; moved known folders by moving the files back and pointing Windows
//! at the old location ([`diskmate_actions::restore_recycled`],
//! [`diskmate_actions::undo_migration`],
//! [`diskmate_actions::undo_relocation`]). Permanent deletion, commands and
//! compacting a virtual disk cannot be undone: their entries say so in
//! [`Entry::undo`], and [`Entry::can_undo`] is false, so the app shows no
//! undo button.
//!
//! Typical use from the app:
//!
//! ```no_run
//! # use diskmate_actions::{DeleteMode, DeletePlan, NoForbiddenRules};
//! # use diskmate_journal::Journal;
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let journal = Journal::open(Journal::default_dir().unwrap())?;
//! let guard = NoForbiddenRules; // the app passes the resolved rule set
//! let plan = DeletePlan::new(vec!["C:/Users/me/AppData/Local/Temp/x".into()], &guard)?;
//! let (id, _report) = journal.run_delete(Some("user-temp"), &plan, DeleteMode::RecycleBin, &guard)?;
//! for entry in journal.recent(20)? {
//!     println!("{} {:?} undo: {}", entry.id, entry.action, entry.can_undo());
//! }
//! let entry = journal.undo(&id, &guard)?;
//! assert!(entry.undo_error.is_none());
//! # Ok(()) }
//! ```

mod entry;

use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use diskmate_actions::{
    restore_recycled, undo_migration, undo_relocation, ActionError, Cleanup, CommandPlan,
    CommandReport, CommandStatus, CompactPlan, CompactReport, DeleteMode, DeletePlan, DeleteReport,
    Guard, KnownFolder, KnownFolders, MigratePlan, MigrateReport, MigrateRequest, OnProgress,
    Preview, RelocatePlan, RelocateReport, RelocateRequest, SystemKnownFolders,
};

pub use entry::{Action, Details, Entry, FailedPath, Status, Undo};

/// Environment variable that overrides diskmate's data directory; the
/// journal then lives in `<dir>/journal`. Same variable as the app uses.
pub const DATA_DIR_ENV: &str = "DISKMATE_DATA_DIR";

/// Result type of this crate.
pub type Result<T, E = JournalError> = std::result::Result<T, E>;

/// Why a journal call failed.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// Reading or writing a journal file failed.
    #[error("{op} {}: {source}", .path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// A journal file is not a valid record.
    #[error("journal entry {} is damaged: {source}", .path.display())]
    Damaged {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    /// No entry has this id.
    #[error("no journal entry `{0}`")]
    NotFound(String),

    /// The entry cannot be undone (see [`Entry::undo`]).
    #[error("entry `{id}` cannot be undone: {reason}")]
    CannotUndo { id: String, reason: String },

    /// The action refused to run or failed. Its entry is recorded as
    /// [`Status::Failed`].
    #[error(transparent)]
    Action(#[from] ActionError),
}

fn io_err<'a>(op: &'static str, path: &'a Path) -> impl FnOnce(io::Error) -> JournalError + 'a {
    move |source| JournalError::Io {
        op,
        path: path.to_path_buf(),
        source,
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The journal directory.
#[derive(Debug, Clone)]
pub struct Journal {
    dir: PathBuf,
}

impl Journal {
    /// `%LOCALAPPDATA%/diskmate/journal`, or `<DISKMATE_DATA_DIR>/journal`
    /// when that variable is set. `None` when the local app data directory
    /// is unknown.
    pub fn default_dir() -> Option<PathBuf> {
        let data = match std::env::var_os(DATA_DIR_ENV) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("diskmate"),
        };
        Some(data.join("journal"))
    }

    /// Opens (and creates, if needed) the journal in `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(io_err("create", &dir))?;
        Ok(Journal { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes a [`Status::Running`] entry for an action that is about to
    /// start. Run the action only when this succeeded, then call
    /// [`Journal::finish`]. The `run_*` methods do all three steps.
    pub fn begin(
        &self,
        rule: Option<&str>,
        action: Action,
        paths: Vec<PathBuf>,
        size: u64,
    ) -> Result<Entry> {
        let started_at = now_ms();
        let pid = std::process::id();
        let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            id: format!("{started_at:013}-{pid}-{n:04}"),
            pid,
            started_at,
            finished_at: None,
            rule: rule.map(str::to_string),
            action,
            paths,
            size,
            status: Status::Running,
            details: Details::default(),
            undo: Undo::Unavailable {
                reason: "the action has not finished".into(),
            },
            undo_error: None,
        };
        self.save(&entry)?;
        Ok(entry)
    }

    /// Records how a started action ended: `Ok` with what it did, or `Err`
    /// with the error message. Decides whether it can be undone.
    pub fn finish(
        &self,
        entry: &mut Entry,
        result: std::result::Result<Details, String>,
    ) -> Result<()> {
        entry.finished_at = Some(now_ms());
        match result {
            Ok(details) => {
                entry.details = details;
                entry.status = Status::Succeeded;
            }
            Err(error) => entry.status = Status::Failed { error },
        }
        entry.undo = undo_state(entry);
        self.save(entry)
    }

    /// The entry with this id.
    pub fn get(&self, id: &str) -> Result<Entry> {
        if !valid_id(id) {
            return Err(JournalError::NotFound(id.to_string()));
        }
        let path = self.path_of(id);
        if !path.exists() {
            return Err(JournalError::NotFound(id.to_string()));
        }
        load(&path)
    }

    /// Up to `limit` entries, newest first. Damaged files are skipped (and
    /// logged).
    pub fn recent(&self, limit: usize) -> Result<Vec<Entry>> {
        let mut files = self.files()?;
        files.sort_unstable_by(|a, b| b.cmp(a));
        let mut entries = Vec::new();
        for path in files {
            if entries.len() >= limit {
                break;
            }
            match load(&path) {
                Ok(entry) => entries.push(entry),
                Err(e) => tracing::warn!("skipping journal entry: {e}"),
            }
        }
        Ok(entries)
    }

    /// Entries whose action, or undo, was cut short by a crash, newest
    /// first.
    pub fn interrupted(&self) -> Result<Vec<Entry>> {
        Ok(self
            .recent(usize::MAX)?
            .into_iter()
            .filter(Entry::interrupted)
            .collect())
    }

    /// Undoes the entry and returns it updated.
    ///
    /// Fails without touching anything when the entry is unknown or cannot
    /// be undone. When the undo itself runs into problems (a path exists
    /// again, the recycle bin was emptied, a program holds the files, ...)
    /// the entry is returned with [`Entry::undo_error`] set; it stays
    /// [`Undo::Available`] when trying again may work.
    pub fn undo(&self, id: &str, guard: &dyn Guard) -> Result<Entry> {
        self.undo_with(id, guard, &SystemKnownFolders, &mut |_| {
            ControlFlow::Continue(())
        })
    }

    /// Like [`Journal::undo`], with the known folders to use and a progress
    /// callback for moving a known folder back (other undos ignore both).
    /// Cancelling through `progress` leaves the folder where it is and the
    /// entry [`Undo::Available`].
    pub fn undo_with(
        &self,
        id: &str,
        guard: &dyn Guard,
        folders: &dyn KnownFolders,
        progress: &mut OnProgress<'_>,
    ) -> Result<Entry> {
        let mut entry = self.get(id)?;
        if !entry.can_undo() {
            let reason = match &entry.undo {
                Undo::Unavailable { reason } => reason.clone(),
                Undo::Done { .. } => "it was undone already".into(),
                Undo::Running { .. } => "an undo is running or was interrupted".into(),
                Undo::Available => unreachable!(),
            };
            return Err(JournalError::CannotUndo {
                id: id.to_string(),
                reason,
            });
        }
        entry.undo = Undo::Running {
            pid: std::process::id(),
        };
        self.save(&entry)?;

        match entry.action.clone() {
            Action::Recycle => self.undo_recycle(&mut entry, guard),
            Action::Migrate {
                destination,
                processes,
            } => undo_migrate(&mut entry, &destination, &processes, guard),
            Action::RelocateKnownFolder {
                folder,
                destination,
                processes,
                ..
            } => undo_relocate(
                &mut entry,
                &folder,
                &destination,
                &processes,
                (folders, guard),
                progress,
            ),
            _ => unreachable!("only undoable actions are Available"),
        }
        self.save(&entry)?;
        Ok(entry)
    }

    fn undo_recycle(&self, entry: &mut Entry, guard: &dyn Guard) {
        let from = from_ms(entry.started_at);
        let until = from_ms(entry.finished_at.unwrap_or(entry.started_at));
        let report = match restore_recycled(&entry.details.recycled, from, until, guard) {
            Ok(report) => report,
            Err(e) => {
                entry.undo = Undo::Available;
                entry.undo_error = Some(e.to_string());
                return;
            }
        };
        let mut problems = Vec::new();
        if !report.not_found.is_empty() {
            problems.push(format!(
                "no longer in the recycle bin: {}",
                join(&report.not_found)
            ));
        }
        if !report.occupied.is_empty() {
            problems.push(format!(
                "something else exists there now: {}",
                join(&report.occupied)
            ));
        }
        for (path, reason) in &report.failed {
            problems.push(format!("{}: {reason}", path.display()));
        }
        // Keep only what a later attempt might still restore.
        let mut remaining = report.occupied.clone();
        remaining.extend(report.failed.iter().map(|(p, _)| p.clone()));
        entry.details.recycled = remaining;
        entry.undo_error = (!problems.is_empty()).then(|| problems.join("; "));
        entry.undo = if !entry.details.recycled.is_empty() {
            Undo::Available
        } else if report.restored.is_empty() {
            Undo::Unavailable {
                reason: "the items are no longer in the recycle bin".into(),
            }
        } else {
            Undo::Done { at: now_ms() }
        };
    }

    /// Shared by the `run_*` methods: begin, run the action, finish.
    /// `details` turns the report into what is recorded, plus an error
    /// message when the action ran but did not succeed (a command's exit
    /// code).
    fn record<T>(
        &self,
        rule: Option<&str>,
        action: Action,
        paths: Vec<PathBuf>,
        preview: &Preview,
        run: impl FnOnce() -> std::result::Result<T, ActionError>,
        details: impl FnOnce(&T) -> (Details, Option<String>),
    ) -> Result<(String, T)> {
        let size = preview.frees.unwrap_or(preview.total.bytes);
        let mut entry = self.begin(rule, action, paths, size)?;
        match run() {
            Ok(report) => {
                match details(&report) {
                    (d, None) => self.finish(&mut entry, Ok(d))?,
                    (d, Some(error)) => {
                        entry.details = d;
                        self.finish(&mut entry, Err(error))?;
                    }
                }
                Ok((entry.id, report))
            }
            Err(e) => {
                self.finish(&mut entry, Err(e.to_string()))?;
                Err(e.into())
            }
        }
    }

    /// Runs a deletion and records it. Returns the entry id and the
    /// report. Recycle-bin deletions can be undone; permanent ones cannot.
    pub fn run_delete(
        &self,
        rule: Option<&str>,
        plan: &DeletePlan,
        mode: DeleteMode,
        guard: &dyn Guard,
    ) -> Result<(String, DeleteReport)> {
        let action = match mode {
            DeleteMode::RecycleBin => Action::Recycle,
            DeleteMode::Permanent(_) => Action::DeletePermanently,
        };
        self.record(
            rule,
            action,
            plan.paths().to_vec(),
            plan.preview(),
            || plan.execute(mode, guard),
            |r| (delete_details(r), None),
        )
    }

    /// Runs a command and records it. A non-zero exit code or a timeout is
    /// recorded as [`Status::Failed`] but still returned as `Ok` with the
    /// report. Cannot be undone.
    pub fn run_command(
        &self,
        rule: Option<&str>,
        plan: &CommandPlan,
        guard: &dyn Guard,
    ) -> Result<(String, CommandReport)> {
        let paths = plan
            .preview()
            .paths
            .iter()
            .map(|p| p.path.clone())
            .collect();
        self.record(
            rule,
            Action::Command {
                run: plan.run().to_string(),
            },
            paths,
            plan.preview(),
            || plan.execute(guard),
            command_details,
        )
    }

    /// Runs a migration and records it. Can be undone.
    pub fn run_migrate(
        &self,
        rule: Option<&str>,
        plan: &MigratePlan,
        guard: &dyn Guard,
    ) -> Result<(String, MigrateReport)> {
        let req = plan.request();
        self.record(
            rule,
            Action::Migrate {
                destination: req.destination.clone(),
                processes: req.processes.clone(),
            },
            vec![req.source.clone()],
            plan.preview(),
            || plan.execute(guard),
            |r| {
                (
                    Details {
                        freed: if r.leftover.is_some() {
                            0
                        } else {
                            r.copied.bytes
                        },
                        leftover: r.leftover.clone(),
                        ..Details::default()
                    },
                    None,
                )
            },
        )
    }

    /// Moves a known folder to another drive and records it. The entry is
    /// written before the move starts, so a crash shows up as an
    /// interrupted entry. Can be undone. `progress` is passed on to
    /// [`RelocatePlan::execute`].
    pub fn run_relocate(
        &self,
        plan: &RelocatePlan,
        folders: &dyn KnownFolders,
        guard: &dyn Guard,
        progress: &mut OnProgress<'_>,
    ) -> Result<(String, RelocateReport)> {
        let req = plan.request();
        self.record(
            None,
            Action::RelocateKnownFolder {
                folder: req.folder.key().to_string(),
                destination: req.destination.clone(),
                recycled_originals: req.cleanup == Cleanup::RecycleBin,
                processes: req.processes.clone(),
            },
            vec![plan.source().to_path_buf()],
            plan.preview(),
            || plan.execute(folders, guard, progress),
            |r| (relocate_details(r), None),
        )
    }

    /// Compacts a virtual disk and records it. Nothing to undo.
    pub fn run_compact(
        &self,
        rule: Option<&str>,
        plan: &CompactPlan,
        guard: &dyn Guard,
        timeout: Option<Duration>,
    ) -> Result<(String, CompactReport)> {
        self.record(
            rule,
            Action::CompactVdisk,
            vec![plan.path().to_path_buf()],
            plan.preview(),
            || plan.execute(guard, timeout),
            |r| (compact_details(r), None),
        )
    }

    fn path_of(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn files(&self) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for item in fs::read_dir(&self.dir).map_err(io_err("read", &self.dir))? {
            let path = item.map_err(io_err("read", &self.dir))?.path();
            if path.extension().is_some_and(|e| e == "json") {
                files.push(path);
            }
        }
        Ok(files)
    }

    /// Writes the entry to a temporary file and renames it over the record.
    fn save(&self, entry: &Entry) -> Result<()> {
        let path = self.path_of(&entry.id);
        let tmp = self.dir.join(format!("{}.json.tmp", entry.id));
        let text = serde_json::to_vec_pretty(entry).expect("entries always serialize");
        fs::write(&tmp, text).map_err(io_err("write", &tmp))?;
        fs::rename(&tmp, &path).map_err(io_err("write", &path))
    }
}

/// What a deletion did, as recorded in the journal. Public so that a
/// deletion run elsewhere (by the elevated helper) is recorded the same way.
pub fn delete_details(r: &DeleteReport) -> Details {
    Details {
        freed: r.freed,
        recycled: r.recycled.clone(),
        skipped_in_use: r.skipped_in_use.clone(),
        failed: r
            .failed
            .iter()
            .map(|(path, reason)| FailedPath {
                path: path.clone(),
                reason: reason.clone(),
            })
            .collect(),
        missing: r.missing.clone(),
        ..Details::default()
    }
}

/// What a command did, plus the error to record when it ran but did not
/// succeed (non-zero exit code, timeout).
pub fn command_details(r: &CommandReport) -> (Details, Option<String>) {
    let mut d = Details {
        freed: r.freed,
        ..Details::default()
    };
    match r.output.status {
        CommandStatus::Exited(0) => {
            d.exit_code = Some(0);
            (d, None)
        }
        CommandStatus::Exited(code) => {
            d.exit_code = Some(code);
            (d, Some(format!("the command exited with code {code}")))
        }
        CommandStatus::TimedOut => {
            d.timed_out = true;
            (d, Some("the command timed out".into()))
        }
    }
}

/// What compacting a virtual disk did.
pub fn compact_details(r: &CompactReport) -> Details {
    Details {
        freed: r.freed,
        ..Details::default()
    }
}

/// What moving a known folder did.
pub fn relocate_details(r: &RelocateReport) -> Details {
    Details {
        freed: r.freed,
        recycled: r.recycled.clone(),
        skipped_in_use: r.skipped_in_use.clone(),
        failed: r
            .failed
            .iter()
            .map(|(path, reason)| FailedPath {
                path: path.clone(),
                reason: reason.clone(),
            })
            .collect(),
        leftover: r.leftover.clone(),
        ..Details::default()
    }
}

fn undo_relocate(
    entry: &mut Entry,
    folder: &str,
    destination: &Path,
    processes: &[String],
    (folders, guard): (&dyn KnownFolders, &dyn Guard),
    progress: &mut OnProgress<'_>,
) {
    let (Some(source), Some(folder)) =
        (entry.paths.first().cloned(), KnownFolder::from_key(folder))
    else {
        entry.undo = Undo::Unavailable {
            reason: "the entry does not name a known folder and its old location".into(),
        };
        return;
    };
    match undo_relocation(
        folder,
        &source,
        destination,
        processes,
        RelocateRequest::DEFAULT_RESERVE,
        folders,
        guard,
        progress,
    ) {
        Ok(report) => {
            entry.undo = Undo::Done { at: now_ms() };
            entry.undo_error = None;
            entry.details.leftover = report.leftover;
        }
        Err(e) => {
            entry.undo = Undo::Available;
            entry.undo_error = Some(e.to_string());
        }
    }
}

fn undo_migrate(entry: &mut Entry, destination: &Path, processes: &[String], guard: &dyn Guard) {
    let Some(source) = entry.paths.first().cloned() else {
        entry.undo = Undo::Unavailable {
            reason: "the entry has no source path".into(),
        };
        return;
    };
    match undo_migration(
        &source,
        destination,
        processes,
        MigrateRequest::DEFAULT_RESERVE,
        guard,
    ) {
        Ok(report) => {
            entry.undo = Undo::Done { at: now_ms() };
            entry.undo_error = None;
            entry.details.leftover = report.leftover;
        }
        Err(e) => {
            entry.undo = Undo::Available;
            entry.undo_error = Some(e.to_string());
        }
    }
}

/// Undo state of a finished entry.
fn undo_state(entry: &Entry) -> Undo {
    let unavailable = |reason: &str| Undo::Unavailable {
        reason: reason.into(),
    };
    match (&entry.action, &entry.status) {
        (Action::DeletePermanently, _) => unavailable("deleted permanently"),
        (Action::Command { .. }, _) => unavailable("commands cannot be undone"),
        (Action::CompactVdisk, _) => unavailable("compacting a virtual disk needs no undo"),
        (_, Status::Failed { .. }) => unavailable("the action failed; nothing was changed"),
        (Action::Recycle, Status::Succeeded) if entry.details.recycled.is_empty() => {
            unavailable("nothing went to the recycle bin")
        }
        (
            Action::Recycle | Action::Migrate { .. } | Action::RelocateKnownFolder { .. },
            Status::Succeeded,
        ) => Undo::Available,
        (_, Status::Running | Status::Interrupted) => unavailable("the action has not finished"),
    }
}

/// Reads an entry. A `Running` entry of another process is reported as
/// [`Status::Interrupted`].
fn load(path: &Path) -> Result<Entry> {
    let text = fs::read(path).map_err(io_err("read", path))?;
    let mut entry: Entry =
        serde_json::from_slice(&text).map_err(|source| JournalError::Damaged {
            path: path.to_path_buf(),
            source,
        })?;
    if entry.status == Status::Running && entry.pid != std::process::id() {
        entry.status = Status::Interrupted;
        entry.undo = Undo::Unavailable {
            reason: "diskmate stopped before the action finished; check the paths".into(),
        };
    }
    Ok(entry)
}

/// Ids are generated by [`Journal::begin`]; anything else (path
/// separators, `..`) is rejected before it reaches the file system.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

fn join(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn from_ms(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal() -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal")).unwrap();
        (dir, journal)
    }

    #[test]
    fn begin_writes_a_running_entry_that_finish_completes() {
        let (_dir, journal) = journal();
        let mut entry = journal
            .begin(
                Some("npm-cache"),
                Action::Command {
                    run: "npm cache clean --force".into(),
                },
                vec![PathBuf::from("C:/x")],
                42,
            )
            .unwrap();
        let read = journal.get(&entry.id).unwrap();
        assert_eq!(read.status, Status::Running);
        assert_eq!(read.rule.as_deref(), Some("npm-cache"));
        assert_eq!(read.size, 42);

        journal
            .finish(
                &mut entry,
                Ok(Details {
                    freed: 40,
                    exit_code: Some(0),
                    ..Details::default()
                }),
            )
            .unwrap();
        let read = journal.get(&entry.id).unwrap();
        assert_eq!(read.status, Status::Succeeded);
        assert_eq!(read.details.freed, 40);
        assert!(read.finished_at.is_some());
        assert!(!read.can_undo());
        assert!(matches!(read.undo, Undo::Unavailable { .. }));
    }

    #[test]
    fn undo_state_follows_the_action() {
        let (_dir, journal) = journal();
        let finish = |action: Action, details: Details| {
            let mut e = journal.begin(None, action, vec![], 0).unwrap();
            journal.finish(&mut e, Ok(details)).unwrap();
            e
        };
        let recycled = Details {
            recycled: vec![PathBuf::from("C:/x")],
            ..Details::default()
        };
        assert!(finish(Action::Recycle, recycled.clone()).can_undo());
        assert!(!finish(Action::Recycle, Details::default()).can_undo());
        assert!(!finish(Action::DeletePermanently, Details::default()).can_undo());
        assert!(!finish(Action::CompactVdisk, Details::default()).can_undo());
        let migrate = Action::Migrate {
            destination: "D:/x".into(),
            processes: vec![],
        };
        assert!(finish(migrate.clone(), Details::default()).can_undo());

        let mut failed = journal.begin(None, migrate, vec![], 0).unwrap();
        journal.finish(&mut failed, Err("boom".into())).unwrap();
        assert!(!failed.can_undo());
        assert_eq!(
            failed.status,
            Status::Failed {
                error: "boom".into()
            }
        );
    }

    #[test]
    fn running_entry_of_another_process_reads_as_interrupted() {
        let (_dir, journal) = journal();
        let mut entry = journal.begin(None, Action::Recycle, vec![], 0).unwrap();
        // Pretend a process that has since crashed wrote it.
        entry.pid = entry.pid.wrapping_add(1);
        journal.save(&entry).unwrap();

        let read = journal.get(&entry.id).unwrap();
        assert_eq!(read.status, Status::Interrupted);
        assert!(read.interrupted());
        assert!(!read.can_undo());
        let interrupted = journal.interrupted().unwrap();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].id, entry.id);
    }

    #[test]
    fn recent_is_newest_first_limited_and_skips_damaged_files() {
        let (_dir, journal) = journal();
        let ids: Vec<String> = (0..3)
            .map(|_| {
                let e = journal.begin(None, Action::Recycle, vec![], 0).unwrap();
                std::thread::sleep(Duration::from_millis(2));
                e.id
            })
            .collect();
        fs::write(
            journal.dir().join("9999999999999-1-0001.json"),
            b"{not json",
        )
        .unwrap();
        fs::write(journal.dir().join("notes.txt"), b"ignored").unwrap();

        let recent = journal.recent(2).unwrap();
        let got: Vec<&str> = recent.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(got, [ids[2].as_str(), ids[1].as_str()]);
        assert_eq!(journal.recent(10).unwrap().len(), 3);
    }

    #[test]
    fn undo_refuses_entries_that_cannot_be_undone() {
        let (_dir, journal) = journal();
        let mut e = journal
            .begin(None, Action::DeletePermanently, vec![], 0)
            .unwrap();
        journal.finish(&mut e, Ok(Details::default())).unwrap();
        let err = journal
            .undo(&e.id, &diskmate_actions::NoForbiddenRules)
            .unwrap_err();
        assert!(matches!(err, JournalError::CannotUndo { .. }), "{err}");
        assert!(matches!(
            journal.undo("../x", &diskmate_actions::NoForbiddenRules),
            Err(JournalError::NotFound(_))
        ));
    }

    #[test]
    fn entries_are_stored_as_readable_json() {
        let (_dir, journal) = journal();
        let e = journal
            .begin(Some("r"), Action::Recycle, vec!["C:/a".into()], 7)
            .unwrap();
        let text = fs::read_to_string(journal.dir().join(format!("{}.json", e.id))).unwrap();
        assert!(text.contains("\"type\": \"recycle\""), "{text}");
        assert!(text.contains("\"state\": \"running\""), "{text}");
        assert!(!journal.dir().join(format!("{}.json.tmp", e.id)).exists());
    }
}
