//! `diskmate-helper.exe --pipe <name> --user <SID>`: started by diskmate
//! with administrator rights; see the library documentation.

// No console window.
#![windows_subsystem = "windows"]

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(windows)]
    diskmate_helper::server::harden();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args = match diskmate_helper::Args::parse(&args) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("diskmate-helper: {err}");
            return ExitCode::from(2);
        }
    };
    serve(&args)
}

#[cfg(windows)]
fn serve(args: &diskmate_helper::Args) -> ExitCode {
    match diskmate_helper::server::run(&args.pipe, &args.user) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("diskmate-helper: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn serve(_args: &diskmate_helper::Args) -> ExitCode {
    eprintln!("diskmate-helper: only runs on Windows");
    ExitCode::FAILURE
}
