//! Answering requests: check them against the [`Policy`], run what is
//! allowed with the actions crate, report what happened.

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use diskmate_actions::{
    run_program, ActionError, CommandOutput, CommandPlan, CommandStatus, CompactPlan, DeleteMode,
    DeletePlan,
};
use diskmate_journal::{command_details, compact_details, delete_details, Action as Recorded};
use diskmate_rules::{Action, Deletion, Environment};

use crate::policy::{Approved, Policy};
use crate::protocol::{FailureKind, ProgramOutput, Request, Response, RunResult, PROTOCOL_VERSION};

/// The helper exits after this long without a request.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Arguments of DISM's component store analysis. `/English` keeps the
/// output parseable on every Windows display language.
pub const ANALYZE_COMPONENT_STORE: [&str; 4] = [
    "/Online",
    "/English",
    "/Cleanup-Image",
    "/AnalyzeComponentStore",
];

/// The analysis usually takes well under a minute; give up after this.
pub const ANALYZE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Runs DISM's component store analysis. DISM is started by full path from
/// the Windows system directory, never looked up in the current directory
/// or on `PATH`. Needs administrator rights.
pub fn analyze_component_store() -> Result<CommandOutput, ActionError> {
    let dism = dism_path()
        .ok_or_else(|| ActionError::Invalid("cannot find the Windows system directory".into()))?;
    let mut command = Command::new(dism);
    command.args(ANALYZE_COMPONENT_STORE);
    run_program(command, ANALYZE_TIMEOUT)
}

/// Full path of DISM in the Windows system directory.
pub fn dism_path() -> Option<PathBuf> {
    diskmate_actions::system_dir().map(|dir| dir.join("Dism.exe"))
}

/// Answers one request. Blocks for as long as the action takes.
pub fn handle(policy: &Policy, env: &dyn Environment, request: Request) -> Response {
    match request {
        Request::Hello { version } if version == PROTOCOL_VERSION => Response::Ready {
            version: PROTOCOL_VERSION,
        },
        Request::Hello { version } => Response::Refused {
            reason: format!(
                "protocol version {version} is not supported (the helper speaks {PROTOCOL_VERSION})"
            ),
        },
        Request::Run { rule, paths } => match policy.approve(&rule, &paths, env) {
            Ok(approved) => run(&approved),
            Err(refusal) => Response::Refused {
                reason: refusal.to_string(),
            },
        },
        Request::AnalyzeComponentStore => match analyze_component_store() {
            Ok(output) => Response::Analysis(program_output(&output)),
            Err(err) => failed(&err),
        },
        // Answered by several messages: see `crate::scan::serve`.
        Request::ScanVolume { .. } => Response::Refused {
            reason: "a volume scan cannot be answered with a single message".into(),
        },
    }
}

fn program_output(output: &CommandOutput) -> ProgramOutput {
    ProgramOutput {
        exit_code: match output.status {
            CommandStatus::Exited(code) => Some(code),
            CommandStatus::TimedOut => None,
        },
        stdout: output.stdout.clone(),
        stderr: output.stderr.clone(),
    }
}

fn failed(err: &ActionError) -> Response {
    let kind = match err {
        ActionError::Forbidden { .. } => FailureKind::Forbidden,
        ActionError::UnsafePath { .. } => FailureKind::UnsafePath,
        ActionError::InUse { .. } => FailureKind::InUse,
        ActionError::ProcessesRunning(_) => FailureKind::ProcessesRunning,
        ActionError::NeedsAdmin => FailureKind::NeedsAdmin,
        _ => FailureKind::Other,
    };
    Response::Failed {
        kind,
        message: err.to_string(),
    }
}

/// Runs the approved rule's own action on the approved paths. Every plan
/// checks the paths against the guard again before touching them.
fn run(approved: &Approved) -> Response {
    let guard = &approved.guard;
    let paths = approved.paths.clone();
    let result = match &approved.rule.action {
        Action::Delete => run_delete(approved.rule.deletion, paths, guard),
        Action::Command { run, timeout_secs } => {
            run_command(run, timeout_secs.map(Duration::from_secs), paths, guard)
        }
        Action::CompactVdisk => run_compact(paths, guard),
        // The policy never approves these.
        Action::None | Action::Migrate => Err(ActionError::Invalid(
            "the helper does not run this kind of action".into(),
        )),
    };
    match result {
        Ok(result) => Response::Done(Box::new(result)),
        Err(err) => failed(&err),
    }
}

fn run_delete(
    deletion: Deletion,
    paths: Vec<PathBuf>,
    guard: &diskmate_rules::Resolved,
) -> Result<RunResult, ActionError> {
    let plan = DeletePlan::new(paths, guard)?;
    let (mode, action) = match deletion {
        Deletion::Recycle => (DeleteMode::RecycleBin, Recorded::Recycle),
        Deletion::Permanent => (
            DeleteMode::Permanent(plan.confirm_permanent()),
            Recorded::DeletePermanently,
        ),
    };
    let size = plan.preview().frees.unwrap_or(plan.preview().total.bytes);
    let report = plan.execute(mode, guard)?;
    Ok(RunResult {
        action,
        size,
        details: delete_details(&report),
        error: None,
        output_tail: None,
    })
}

fn run_command(
    line: &str,
    timeout: Option<Duration>,
    paths: Vec<PathBuf>,
    guard: &diskmate_rules::Resolved,
) -> Result<RunResult, ActionError> {
    let plan = CommandPlan::new(line, timeout, paths, guard)?;
    let size = plan.preview().frees.unwrap_or(plan.preview().total.bytes);
    let report = plan.execute(guard)?;
    let (details, error) = command_details(&report);
    let output_tail = error
        .is_some()
        .then(|| last_line(&report.output.stderr).or_else(|| last_line(&report.output.stdout)))
        .flatten();
    Ok(RunResult {
        action: Recorded::Command {
            run: plan.run().to_string(),
        },
        size,
        details,
        error,
        output_tail,
    })
}

fn run_compact(
    paths: Vec<PathBuf>,
    guard: &diskmate_rules::Resolved,
) -> Result<RunResult, ActionError> {
    let plans = paths
        .into_iter()
        .map(|path| CompactPlan::new(path, guard))
        .collect::<Result<Vec<_>, _>>()?;
    let size = plans.iter().map(|p| p.preview().total.bytes).sum();
    let mut freed = 0u64;
    for plan in &plans {
        let report = plan.execute(guard, None)?;
        freed = freed.saturating_add(compact_details(&report).freed);
    }
    Ok(RunResult {
        action: Recorded::CompactVdisk,
        size,
        details: diskmate_journal::Details {
            freed,
            ..Default::default()
        },
        error: None,
        output_tail: None,
    })
}

/// Last non-empty line of `text`, at most 200 characters.
pub fn last_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(|l| l.chars().take(200).collect())
}

/// When the helper last did something, and whether it is doing something
/// now. The helper exits once it has been idle for [`IDLE_TIMEOUT`].
#[derive(Debug, Clone)]
pub struct Activity(Arc<Mutex<(Instant, usize)>>);

impl Default for Activity {
    fn default() -> Self {
        Activity(Arc::new(Mutex::new((Instant::now(), 0))))
    }
}

impl Activity {
    /// Marks the start of a request; the helper is not idle until the
    /// returned guard is dropped.
    pub fn busy(&self) -> BusyGuard {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.1 += 1;
        state.0 = Instant::now();
        BusyGuard(self.clone())
    }

    /// Whether nothing has run for `limit` (as of `now`).
    pub fn idle_for(&self, limit: Duration, now: Instant) -> bool {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.1 == 0 && now.saturating_duration_since(state.0) >= limit
    }
}

/// See [`Activity::busy`].
pub struct BusyGuard(Activity);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut state = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        state.1 = state.1.saturating_sub(1);
        state.0 = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use diskmate_rules::{parse_rule, RegistryKey, Rule, RuleSet};

    use super::*;

    struct Env(String);

    impl Environment for Env {
        fn var(&self, name: &str) -> Option<String> {
            (name == "ROOT").then(|| self.0.clone())
        }

        fn registry_key_exists(&self, _key: &RegistryKey) -> bool {
            false
        }
    }

    fn rule(id: &str, risk: &str, extra: &str, path: &str) -> Rule {
        let text = format!(
            r#"
[rule]
id = "{id}"
group = "system"
risk = "{risk}"
{extra}
paths = ["{path}"]

[rule.name]
zh = "名"
en = "name"

[rule.explain]
zh = "说明"
en = "explain"
"#
        );
        parse_rule(&text, id).unwrap()
    }

    fn setup() -> (tempfile::TempDir, Policy, Env) {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("Windows/Temp");
        fs::create_dir_all(temp.join("keep")).unwrap();
        fs::write(temp.join("a.tmp"), vec![0u8; 3000]).unwrap();
        fs::write(temp.join("keep/k.tmp"), b"k").unwrap();
        let policy = Policy::new(
            RuleSet::new(vec![
                rule(
                    "windows-temp",
                    "safe",
                    "action = { type = \"delete\" }\nadmin = true\ndelete = \"permanent\"",
                    "%ROOT%/Windows/Temp/*",
                ),
                rule(
                    "forbidden-keep",
                    "forbidden",
                    "",
                    "%ROOT%/Windows/Temp/keep",
                ),
            ])
            .unwrap(),
        );
        let env = Env(dir.path().to_string_lossy().into_owned());
        (dir, policy, env)
    }

    #[test]
    fn hello_checks_the_version() {
        let (_dir, policy, env) = setup();
        assert_eq!(
            handle(
                &policy,
                &env,
                Request::Hello {
                    version: PROTOCOL_VERSION
                }
            ),
            Response::Ready {
                version: PROTOCOL_VERSION
            }
        );
        assert!(matches!(
            handle(&policy, &env, Request::Hello { version: 999 }),
            Response::Refused { .. }
        ));
    }

    #[test]
    fn runs_an_approved_deletion_and_reports_it() {
        let (dir, policy, env) = setup();
        let file = dir.path().join("Windows/Temp/a.tmp");
        let response = handle(
            &policy,
            &env,
            Request::Run {
                rule: "windows-temp".into(),
                paths: vec![file.clone()],
            },
        );
        let Response::Done(result) = response else {
            panic!("{response:?}");
        };
        assert_eq!(result.action, Recorded::DeletePermanently);
        assert!(result.details.freed >= 3000, "{result:?}");
        assert_eq!(result.size, 3000);
        assert!(result.error.is_none());
        assert!(!file.exists());
    }

    #[test]
    fn refused_requests_touch_nothing() {
        let (dir, policy, env) = setup();
        let keep = dir.path().join("Windows/Temp/keep");
        let file = dir.path().join("Windows/Temp/a.tmp");
        for paths in [
            vec![file.clone(), keep.clone()],
            vec![file.clone(), dir.path().join("elsewhere")],
        ] {
            let response = handle(
                &policy,
                &env,
                Request::Run {
                    rule: "windows-temp".into(),
                    paths,
                },
            );
            assert!(matches!(response, Response::Refused { .. }), "{response:?}");
        }
        let response = handle(
            &policy,
            &env,
            Request::Run {
                rule: "forbidden-keep".into(),
                paths: vec![keep.clone()],
            },
        );
        assert!(matches!(response, Response::Refused { .. }), "{response:?}");
        assert!(file.exists());
        assert!(keep.join("k.tmp").exists());
    }

    #[test]
    fn action_errors_are_reported_by_kind() {
        let err = ActionError::InUse {
            path: PathBuf::from("x"),
        };
        assert!(matches!(
            failed(&err),
            Response::Failed {
                kind: FailureKind::InUse,
                ..
            }
        ));
        assert!(matches!(
            failed(&ActionError::NeedsAdmin),
            Response::Failed {
                kind: FailureKind::NeedsAdmin,
                ..
            }
        ));
    }

    #[test]
    fn idle_only_when_nothing_runs() {
        let activity = Activity::default();
        let later = Instant::now() + Duration::from_secs(600);
        assert!(activity.idle_for(Duration::from_secs(300), later));
        let guard = activity.busy();
        assert!(!activity.idle_for(Duration::from_secs(300), later));
        drop(guard);
        assert!(!activity.idle_for(Duration::from_secs(300), Instant::now()));
        assert!(activity.idle_for(
            Duration::from_secs(300),
            Instant::now() + Duration::from_secs(301)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn dism_is_started_from_the_system_directory() {
        let dism = dism_path().unwrap();
        assert!(dism.is_absolute(), "{}", dism.display());
        let dir = dism.parent().unwrap();
        assert!(
            dir.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("System32")),
            "{}",
            dism.display()
        );
        let windir = std::env::var_os("SystemRoot").unwrap();
        assert!(
            dir.to_string_lossy()
                .to_lowercase()
                .starts_with(&windir.to_string_lossy().to_lowercase()),
            "{}",
            dism.display()
        );
    }

    #[test]
    fn last_line_skips_blank_lines() {
        assert_eq!(last_line("a\nb\n\n  \n"), Some("b".to_string()));
        assert_eq!(last_line(""), None);
    }
}
