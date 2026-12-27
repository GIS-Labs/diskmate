//! Actions: delete, migrate, run commands and compact virtual disks.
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
//! Actions that need administrator rights fail with
//! [`ActionError::NeedsAdmin`] when run without them. The app runs the
//! actions of rules marked `admin = true` through the elevated helper
//! (`diskmate-helper` crate) instead, or offers to restart as
//! administrator.

mod command;
mod delete;
mod error;
mod fsops;
mod guard;
mod migrate;
mod preview;
mod process;
mod restore;
mod sys;
mod vdisk;

pub use command::{
    run_command, run_program, CommandOutput, CommandPlan, CommandReport, CommandStatus,
};
pub use delete::{DeleteMode, DeletePlan, DeleteReport, PermanentConfirmation};
pub use error::ActionError;
pub use guard::{Guard, NoForbiddenRules};
pub use migrate::{MigratePlan, MigrateReport, MigrateRequest};
pub use preview::{PathPreview, Preview, Size};
pub use process::running_processes;
pub use restore::{restore_recycled, undo_migration, RestoreReport, UndoMigrateReport};
pub use sys::{available_space, disk_space, is_elevated, system_dir, system_program};
pub use vdisk::{CompactPlan, CompactReport, VdiskKind};

/// Result type of this crate.
pub type Result<T, E = ActionError> = std::result::Result<T, E>;
