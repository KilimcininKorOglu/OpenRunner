//! `OpenRunner`: a self-hosted runner for GitHub Actions.

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use openrunner::app::{self, TERMINATED_ERROR};
use openrunner::config::DEFAULT_CONFIG_PATH;
use openrunner::console;

fn main() -> ExitCode {
    let result = app::run(
        std::env::args_os().skip(1),
        std::env::vars_os(),
        Path::new(DEFAULT_CONFIG_PATH),
        console::standard(),
    );
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            // Standard error is the only channel left; the exit code reports
            // the failure even when this write fails.
            if writeln!(io::stderr(), "{error}").is_err() {
                return ExitCode::from(TERMINATED_ERROR);
            }
            ExitCode::from(TERMINATED_ERROR)
        }
    }
}
