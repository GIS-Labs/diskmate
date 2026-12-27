//! Validated rule types.

use serde::Deserialize;

use crate::detect::RegistryKey;
use crate::filter::Filter;
use crate::pattern::PathPattern;

/// How risky it is to act on a rule's paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Can be cleaned without asking; regenerated when needed.
    Safe,
    /// Can be cleaned, but the user should look first.
    Confirm,
    /// Should be moved to another drive rather than deleted.
    Migrate,
    /// Must never be touched. Size is shown, every action is refused.
    Forbidden,
}

/// What diskmate does with a rule's paths. Executed by the `actions` crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing to execute: the rule only shows usage (and its explanation
    /// tells the user what to do).
    None,
    /// Delete the matched paths (to the recycle bin by default).
    Delete,
    /// Run a command, e.g. `npm cache clean --force`.
    Command {
        run: String,
        /// Give up after this many seconds. `None` uses the default.
        timeout_secs: Option<u64>,
    },
    /// Move the matched paths to another drive and leave a junction.
    Migrate,
    /// Compact a virtual disk (Docker Desktop, WSL).
    CompactVdisk,
}

/// How much of a rule's size its action can free, as far as diskmate can
/// tell before running it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Estimate {
    /// The size of the matched paths: deleting or moving them frees it all.
    #[default]
    Size,
    /// Only known after the action has run, e.g. how much compacting a
    /// virtual disk gives back. Never counted as reclaimable.
    AfterAction,
    /// The Windows component store (WinSxS): most of its size is hard links
    /// shared with the system, so only DISM's component store analysis can
    /// tell what cleaning frees. Not counted until that analysis has run.
    ComponentStore,
}

/// Text in both supported languages.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalizedText {
    pub zh: String,
    pub en: String,
}

/// UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Zh,
    En,
}

impl LocalizedText {
    /// The text in `lang`.
    pub fn get(&self, lang: Lang) -> &str {
        match lang {
            Lang::Zh => &self.zh,
            Lang::En => &self.en,
        }
    }
}

/// Conditions that must all hold for a rule to be shown. Empty lists hold
/// trivially.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detect {
    /// At least one path from each pattern must exist.
    pub paths: Vec<PathPattern>,
    /// Each command must be found on `PATH`.
    pub commands: Vec<String>,
    /// Each registry key must exist.
    pub registry: Vec<RegistryKey>,
}

impl Detect {
    /// Whether there are no conditions at all.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.commands.is_empty() && self.registry.is_empty()
    }
}

/// One rule, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Unique id, lower-case letters, digits and `-`.
    pub id: String,
    /// Group used to organize rules (`system`, `browser`, `dev`, ...).
    pub group: String,
    pub risk: Risk,
    pub action: Action,
    /// Paths the rule covers. Never empty.
    pub paths: Vec<PathPattern>,
    pub detect: Detect,
    /// Conditions on single files (`min_size`, `older_than_days`). When set,
    /// the rule lists only the files below its paths that pass.
    pub filter: Filter,
    /// How the space the action frees is estimated.
    pub estimate: Estimate,
    pub name: LocalizedText,
    pub explain: LocalizedText,
    /// Where the rule came from (file path), for error messages.
    pub origin: String,
}

/// A collection of rules with unique ids.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    rules: Vec<Rule>,
}

impl RuleSet {
    /// Builds a set. Fails on the first duplicate id.
    pub fn new(rules: Vec<Rule>) -> Result<Self, crate::RuleError> {
        let mut set = Self::default();
        for rule in rules {
            set.insert(rule)?;
        }
        Ok(set)
    }

    /// Adds a rule unless one with the same id is already present.
    pub fn insert(&mut self, rule: Rule) -> Result<(), crate::RuleError> {
        if let Some(first) = self.get(&rule.id) {
            return Err(crate::RuleError::DuplicateId {
                origin: rule.origin.clone(),
                id: rule.id.clone(),
                first: first.origin.clone(),
            });
        }
        self.rules.push(rule);
        Ok(())
    }

    /// The rule with this id.
    pub fn get(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.id == id)
    }

    /// All rules, in load order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}
