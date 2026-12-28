//! Actions: delete, migrate, move known folders, run commands and compact
//! virtual disks.
//!
//! Every action works in two steps:
//!
//! 1. Build a plan ([`DeletePlan::new`], [`CommandPlan::new`],
//!    [`MigratePlan::new`], [`CompactPlan::new`]). This checks the paths,
//!    measures them and returns a [`Preview`]: which paths are involved and
//!    how much space the action is expected to free. Nothing on disk changes.
//! 2. Call `execute` on the plan. It checks everything again right before
//!    touching a path, does the work and returns a report.
//!
//! **Forbidden paths are refused.** Every plan and every `execute` takes a
//! [`Guard`], normally the [`diskmate_rules::Resolved`] rule set. A path that
//! a forbidden rule protects (or a drive root, or a relative path) makes the
//! action fail with [`ActionError::Forbidden`] or [`ActionError::UnsafePath`]
//! before anything is touched.
//!
//! [`restore_recycled`] and [`undo_migration`] reverse a recycle-bin
//! deletion and a migration; the journal crate uses them for undo.
//!
//! **Known folders.** [`RelocatePlan`] moves Downloads, Desktop, Documents,
//! Pictures, Videos or Music to another drive and points Windows at the new
//! location, like Explorer's "Properties > Location > Move", with progress,
//! cancel and rollback; [`undo_relocation`] moves it back. Windows is only
//! reached through the [`KnownFolders`] trait ([`SystemKnownFolders`] in the
//! app), so tests run against a stand-in. [`chat_storage`] finds where
//! WeChat, QQ and WeCom keep their files and explains how to move them in
//! each program; diskmate does not move those itself.
//!
//! Actions that need administrator rights fail with
//! [`ActionError::NeedsAdmin`] when run without them. The app runs the
//! actions of rules marked `admin = true` through the elevated helper
//! (`diskmate-helper` crate) instead, or offers to restart as
//! administrator.

mod chat;
mod command;
mod delete;
mod error;
mod fsops;
mod guard;
mod known_folder;
mod migrate;
mod preview;
mod process;
mod relocate;
mod restore;
mod sys;
mod vdisk;

pub use chat::{chat_storage, ChatApp, ChatStorage};

pub use command::{
    run_command, run_program, CommandOutput, CommandPlan, CommandReport, CommandStatus,
};
pub use delete::{DeleteMode, DeletePlan, DeleteReport, PermanentConfirmation};
pub use error::ActionError;
pub use guard::{Guard, NoForbiddenRules};
pub use known_folder::{
    suggested_destination, DriveKind, KnownFolder, KnownFolders, SystemKnownFolders,
};
pub use migrate::{MigratePlan, MigrateReport, MigrateRequest};
pub use preview::{PathPreview, Preview, Size};
pub use process::running_processes;
pub use relocate::{
    undo_relocation, Cleanup, OnProgress, Phase, Progress, RelocatePlan, RelocateReport,
    RelocateRequest, UndoRelocateReport,
};
pub use restore::{restore_recycled, undo_migration, RestoreReport, UndoMigrateReport};
pub use sys::{available_space, disk_space, is_elevated, system_dir, system_program};
pub use vdisk::{CompactPlan, CompactReport, VdiskKind};

/// Result type of this crate.
pub type Result<T, E = ActionError> = std::result::Result<T, E>;
