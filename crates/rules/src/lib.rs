//! Rule engine: loads TOML rules, expands paths, checks detection conditions
//! and matches scan results.
//!
//! The flow is:
//!
//! 1. [`load_dir`] (or [`parse_rule`]) reads rule files into a [`RuleSet`].
//!    Broken files are reported as [`RuleError`]s and skipped; they never
//!    panic.
//! 2. [`RuleSet::resolve`] expands environment variables and wildcards,
//!    checks each rule's detection conditions and finds the paths that
//!    actually exist. Rules whose conditions fail are dropped. Rules with a
//!    file filter (`min_size`, `older_than_days`) keep only the files below
//!    their paths that pass it.
//! 3. [`Resolved::evaluate`] looks up the size of every matched path in the
//!    scan results and works out how much space each rule can free.
//!
//! Forbidden rules (`risk = "forbidden"`) take priority over everything else:
//! any matched path that is, contains or sits inside a forbidden path is
//! marked as blocked, still shows its size, but never counts as reclaimable.
//! Callers that execute actions should also check
//! [`Resolved::forbidden_by`] right before touching a path.
//!
//! The rule file format is documented in `docs/rules.md`.

mod bundled;
mod detect;
mod engine;
mod error;
mod filter;
mod load;
mod model;
mod pattern;

pub use bundled::bundled_rules;
pub use detect::{Environment, RegistryKey, RegistryRoot, SystemEnvironment};
pub use engine::{PathMatch, Resolved, ResolvedRule, RuleMatch, SizeIndex, Usage};
pub use error::RuleError;
pub use filter::Filter;
pub use load::{load_dir, load_file, parse_rule, LoadReport};
pub use model::{
    Action, Deletion, Detect, Estimate, Lang, LocalizedText, Recover, Risk, Rule, RuleSet, Verdict,
};
pub use pattern::PathPattern;
