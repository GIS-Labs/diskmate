//! Running cleanup commands (npm, pip, dotnet, DISM, docker, wsl, ...).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::guard::{self, Guard};
use crate::{fsops, ActionError, Preview, Result};

/// Windows error code for "the requested operation requires elevation";
/// also the exit code DISM uses when it is not run as administrator.
const ERROR_ELEVATION_REQUIRED: i32 = 740;

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandStatus {
    /// The command finished with this exit code.
    Exited(i32),
    /// The command ran past its timeout and was killed (with its child
    /// processes).
    TimedOut,
}

/// Output of a finished command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: CommandStatus,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
}

impl CommandOutput {
    /// Whether the command exited with code 0.
    pub fn success(&self) -> bool {
        self.status == CommandStatus::Exited(0)
    }
}

/// Runs a command line through the shell (`cmd /C` on Windows, so that
/// `npm` finds `npm.cmd`), collects its output and exit code, and kills it
/// after `timeout`.
///
/// Fails with [`ActionError::NeedsAdmin`] when the command needs
/// administrator rights (Windows error 740).
pub fn run_command(line: &str, timeout: Duration) -> Result<CommandOutput> {
    let output = run(shell(line), None, "command", timeout)?;
    if output.status == CommandStatus::Exited(ERROR_ELEVATION_REQUIRED) {
        return Err(ActionError::NeedsAdmin);
    }
    Ok(output)
}

/// Starts a program directly, without a shell, collects its output and exit
/// code, and kills it after `timeout`. Give `cmd` a full path: unlike
/// [`run_command`], nothing is looked up in the current directory.
///
/// Fails with [`ActionError::NeedsAdmin`] when the program needs
/// administrator rights (Windows error 740).
pub fn run_program(cmd: Command, timeout: Duration) -> Result<CommandOutput> {
    let output = run(cmd, None, "program", timeout)?;
    if output.status == CommandStatus::Exited(ERROR_ELEVATION_REQUIRED) {
        return Err(ActionError::NeedsAdmin);
    }
    Ok(output)
}

#[cfg(windows)]
pub(crate) fn shell(line: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(crate::sys::system_program("cmd.exe"));
    // /S: strip the outer quotes and keep the rest of the line verbatim.
    cmd.raw_arg(format!("/D /S /C \"{line}\""));
    cmd
}

#[cfg(not(windows))]
pub(crate) fn shell(line: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(line);
    cmd
}

/// Runs `cmd` with output captured and a timeout. `input`, if given, is
/// written to its standard input, which is then closed; otherwise standard
/// input is empty. `what` names the command in errors.
pub(crate) fn run(
    mut cmd: Command,
    input: Option<&[u8]>,
    what: &'static str,
    timeout: Duration,
) -> Result<CommandOutput> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) {
            ActionError::NeedsAdmin
        } else {
            ActionError::io("start", PathBuf::from(cmd.get_program()), e)
        }
    })?;

    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // From a thread, so a child that does not read cannot block us; the
        // pipe closes when `stdin` is dropped.
        let input = input.to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());

    let deadline = started + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break CommandStatus::Exited(status.code().unwrap_or(-1)),
            Ok(None) if Instant::now() >= deadline => {
                kill_tree(&mut child);
                break CommandStatus::TimedOut;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_tree(&mut child);
                return Err(ActionError::io("wait for", what, e));
            }
        }
    };
    let duration = started.elapsed();

    // A grandchild that escaped the kill may keep the pipes open; do not
    // wait for it forever.
    let grace = Duration::from_secs(2);
    Ok(CommandOutput {
        status,
        stdout: crate::sys::decode_console(&stdout.recv_timeout(grace).unwrap_or_default()),
        stderr: crate::sys::decode_console(&stderr.recv_timeout(grace).unwrap_or_default()),
        duration,
    })
}

fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    rx
}

/// Kills the child and, on Windows, every process it started.
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new(crate::sys::system_program("taskkill.exe"))
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// A command to run for a rule, with the paths it cleans.
#[derive(Debug, Clone)]
pub struct CommandPlan {
    run: String,
    timeout: Duration,
    paths: Vec<PathBuf>,
    preview: Preview,
}

/// Result of [`CommandPlan::execute`].
#[derive(Debug, Clone)]
pub struct CommandReport {
    pub output: CommandOutput,
    /// How much smaller the plan's paths got, in bytes.
    pub freed: u64,
}

impl CommandPlan {
    /// Used when a rule does not set `timeout_secs`.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

    /// Plans to run `run`. `paths` are the paths the command cleans (the
    /// rule's matched paths); they are measured for the preview and must
    /// not be protected. `timeout` of `None` uses [`Self::DEFAULT_TIMEOUT`].
    pub fn new(
        run: impl Into<String>,
        timeout: Option<Duration>,
        paths: Vec<PathBuf>,
        guard: &dyn Guard,
    ) -> Result<Self> {
        let run = run.into();
        if run.trim().is_empty() {
            return Err(ActionError::Invalid("the command is empty".into()));
        }
        for path in &paths {
            guard::check(guard, path)?;
        }
        let preview = Preview::of(&paths);
        Ok(CommandPlan {
            run,
            timeout: timeout.unwrap_or(Self::DEFAULT_TIMEOUT),
            paths,
            preview,
        })
    }

    /// The command line.
    pub fn run(&self) -> &str {
        &self.run
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// What the command is expected to free (the current size of its
    /// paths).
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Checks the paths again, runs the command and measures how much
    /// space it freed. A non-zero exit code or a timeout is reported in the
    /// output, not as an error.
    pub fn execute(&self, guard: &dyn Guard) -> Result<CommandReport> {
        for path in &self.paths {
            guard::check(guard, path)?;
        }
        let before: u64 = self.paths.iter().map(|p| fsops::measure(p).bytes).sum();
        let output = run_command(&self.run, self.timeout)?;
        let after: u64 = self.paths.iter().map(|p| fsops::measure(p).bytes).sum();
        Ok(CommandReport {
            output,
            freed: before.saturating_sub(after),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_is_fed_to_standard_input() {
        #[cfg(windows)]
        let cmd = {
            let mut cmd = Command::new("findstr");
            cmd.arg("^");
            cmd
        };
        #[cfg(not(windows))]
        let cmd = Command::new("cat");
        let out = run(
            cmd,
            Some(b"select vdisk\r\nexit\r\n"),
            "test",
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(out.success(), "{out:?}");
        assert!(out.stdout.contains("select vdisk"), "{out:?}");
        assert!(out.stdout.contains("exit"), "{out:?}");
    }
}
