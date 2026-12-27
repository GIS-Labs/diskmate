//! How much cleaning the Windows component store (WinSxS) would free.
//!
//! Most of WinSxS is hard links shared with System32 and other folders, so
//! adding up its files counts them twice and overstates what cleaning frees
//! many times over. Only DISM knows: `Dism /Online /Cleanup-Image
//! /AnalyzeComponentStore` reports the superseded components and whether a
//! cleanup is recommended. It needs administrator rights.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use diskmate_actions::{run_program, ActionError, CommandStatus};

/// Arguments of the analysis. `/English` keeps the output parseable on every
/// Windows display language.
const ANALYZE: [&str; 4] = [
    "/Online",
    "/English",
    "/Cleanup-Image",
    "/AnalyzeComponentStore",
];

/// Full path of DISM in the Windows system directory. The analysis runs as
/// administrator on every scan without asking, so DISM is never looked up in
/// the current directory or on `PATH`, where another program could pose as
/// it (a portable diskmate typically runs from Downloads).
fn dism_path() -> Option<PathBuf> {
    diskmate_actions::system_dir().map(|dir| dir.join("Dism.exe"))
}

/// The analysis usually takes well under a minute; give up after this.
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// What DISM's component store analysis found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Analysis {
    /// "Backups and Disabled Features": superseded components and their
    /// backups.
    pub backups: u64,
    /// "Cache and Temporary Data".
    pub cache: u64,
    /// "Number of Reclaimable Packages".
    pub reclaimable_packages: u64,
    /// "Component Store Cleanup Recommended".
    pub cleanup_recommended: bool,
}

impl Analysis {
    /// Space a component cleanup can free, at most: the backups and the
    /// cache, when DISM says there is something to clean up; nothing
    /// otherwise.
    pub fn reclaimable(&self) -> u64 {
        if self.cleanup_recommended || self.reclaimable_packages > 0 {
            self.backups.saturating_add(self.cache)
        } else {
            0
        }
    }
}

/// Why there is no analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// diskmate does not run as administrator.
    NeedsAdmin,
    /// DISM failed, timed out or printed something unexpected.
    Failed,
}

/// Runs the analysis. Blocks for as long as DISM takes.
pub fn analyze() -> Result<Analysis, Unavailable> {
    if !diskmate_actions::is_elevated() {
        return Err(Unavailable::NeedsAdmin);
    }
    let Some(dism) = dism_path() else {
        tracing::warn!("cannot find the Windows system directory");
        return Err(Unavailable::Failed);
    };
    let mut command = Command::new(&dism);
    command.args(ANALYZE);
    let output = match run_program(command, TIMEOUT) {
        Ok(output) => output,
        Err(ActionError::NeedsAdmin) => return Err(Unavailable::NeedsAdmin),
        Err(err) => {
            tracing::warn!(%err, "cannot run the component store analysis");
            return Err(Unavailable::Failed);
        }
    };
    if output.status != CommandStatus::Exited(0) {
        tracing::warn!(
            status = ?output.status,
            stdout = %output.stdout,
            stderr = %output.stderr,
            "component store analysis failed"
        );
        return Err(Unavailable::Failed);
    }
    let analysis = parse(&output.stdout);
    if analysis.is_none() {
        tracing::warn!(stdout = %output.stdout, "unexpected component store analysis output");
    }
    analysis.ok_or(Unavailable::Failed)
}

/// Reads the `/English` output of `/AnalyzeComponentStore`:
///
/// ```text
/// Backups and Disabled Features : 2.37 GB
/// Cache and Temporary Data : 491.24 MB
/// Number of Reclaimable Packages : 3
/// Component Store Cleanup Recommended : Yes
/// ```
pub fn parse(output: &str) -> Option<Analysis> {
    let mut backups = None;
    let mut cache = None;
    let mut packages = None;
    let mut recommended = None;
    for line in output.lines() {
        let Some((label, value)) = line.split_once(" : ") else {
            continue;
        };
        let value = value.trim();
        match label.trim().to_ascii_lowercase().as_str() {
            "backups and disabled features" => backups = parse_size(value),
            "cache and temporary data" => cache = parse_size(value),
            "number of reclaimable packages" => packages = value.parse().ok(),
            "component store cleanup recommended" => {
                recommended = match value.to_ascii_lowercase().as_str() {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    Some(Analysis {
        backups: backups?,
        cache: cache?,
        reclaimable_packages: packages?,
        cleanup_recommended: recommended?,
    })
}

/// Parses a DISM size such as `2.37 GB`, `491.24 MB` or `0 bytes`. DISM
/// uses 1 KB = 1024 bytes; the decimal separator follows the system locale
/// even with `/English`, so `2,37 GB` is read as well.
fn parse_size(text: &str) -> Option<u64> {
    let (number, unit) = text.trim().rsplit_once(' ')?;
    let number = if number.contains('.') {
        number.replace(',', "")
    } else {
        number.replace(',', ".")
    };
    let number: f64 = number.trim().parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let shift = match unit.to_ascii_lowercase().as_str() {
        "bytes" | "byte" | "b" => 0,
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        "tb" => 40,
        _ => return None,
    };
    Some((number * (1u64 << shift) as f64).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "
Deployment Image Servicing and Management tool
Version: 10.0.26100.1150

Image Version: 10.0.26100.2605

[===========================100.0%==========================]

Component Store (WinSxS) information:

Windows Explorer Reported Size of Component Store : 17.32 GB

Actual Size of Component Store : 16.90 GB

    Shared with Windows : 12.10 GB
    Backups and Disabled Features : 4.25 GB
    Cache and Temporary Data :  560.50 MB

Date of Last Cleanup : 2026-11-02 10:12:44

Number of Reclaimable Packages : 2
Component Store Cleanup Recommended : Yes

The operation completed successfully.
";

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
    fn reads_the_analysis() {
        let analysis = parse(SAMPLE).unwrap();
        assert_eq!(
            analysis,
            Analysis {
                backups: (4.25 * (1u64 << 30) as f64).round() as u64,
                cache: (560.5 * (1u64 << 20) as f64).round() as u64,
                reclaimable_packages: 2,
                cleanup_recommended: true,
            }
        );
        assert_eq!(analysis.reclaimable(), analysis.backups + analysis.cache);
    }

    #[test]
    fn nothing_is_reclaimable_when_dism_sees_nothing_to_clean() {
        let text = SAMPLE
            .replace("Packages : 2", "Packages : 0")
            .replace("Recommended : Yes", "Recommended : No");
        let analysis = parse(&text).unwrap();
        assert!(!analysis.cleanup_recommended);
        assert_eq!(analysis.reclaimable(), 0);

        // Reclaimable packages alone are enough.
        let text = SAMPLE.replace("Recommended : Yes", "Recommended : No");
        assert!(parse(&text).unwrap().reclaimable() > 0);
    }

    #[test]
    fn incomplete_output_is_rejected() {
        assert_eq!(parse(""), None);
        assert_eq!(
            parse("Error: 740\nElevated permissions are required."),
            None
        );
        let text = SAMPLE.replace("Component Store Cleanup Recommended : Yes", "");
        assert_eq!(parse(&text), None);
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("0 bytes"), Some(0));
        assert_eq!(parse_size("512 bytes"), Some(512));
        assert_eq!(parse_size("1.50 KB"), Some(1536));
        assert_eq!(parse_size("2,00 MB"), Some(2 << 20));
        assert_eq!(parse_size("1,024.00 MB"), Some(1 << 30));
        assert_eq!(parse_size("3 GB"), Some(3 << 30));
        assert_eq!(parse_size("1 TB"), Some(1 << 40));
        assert_eq!(parse_size("12 parsecs"), None);
        assert_eq!(parse_size("GB"), None);
        assert_eq!(parse_size("-1 GB"), None);
    }
}
