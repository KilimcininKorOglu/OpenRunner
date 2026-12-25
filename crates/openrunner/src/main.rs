//! `OpenRunner`: a self-hosted runner for GitHub Actions.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use openrunner::app::{self, AppError, TERMINATED_ERROR};
use openrunner::config::DEFAULT_CONFIG_PATH;
use openrunner::console;

fn config_path_from(value: Option<OsString>) -> PathBuf {
    match value {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(DEFAULT_CONFIG_PATH),
    }
}

/// Does the work of a helper process when this one was started as one, and
/// makes this program the helper of the programs it starts when it was not.
#[cfg(windows)]
fn helper() -> Option<ExitCode> {
    use openrunner_worker::step_host;

    let done = match step_host::serve(std::env::args_os().skip(1)) {
        Some(served) => served.map(|()| Some(ExitCode::SUCCESS)),
        None => step_host::start_through_this_program().map(|()| None),
    };
    done.unwrap_or_else(|error| {
        // The standard error of a helper is closed once its program runs.
        let _ = writeln!(io::stderr(), "{error}");
        Some(ExitCode::from(TERMINATED_ERROR))
    })
}

/// Does the work of the service process or of the process that it starts;
/// `None` when this one is neither.
#[cfg(windows)]
fn service(config_path: &Path) -> Option<Result<u8, AppError>> {
    use openrunner::{cli, hosted, service_host};

    let mut arguments = std::env::args_os().skip(1);
    let (first, None) = (arguments.next()?, arguments.next()) else {
        return None;
    };
    if first == service_host::COMMAND {
        return Some(match service_host::run(config_path) {
            Ok(()) => Ok(0),
            Err(error) => Err(error.into()),
        });
    }
    (first == hosted::SERVE).then(|| {
        hosted::begin()?;
        app::run(
            [OsString::from(cli::RUN)],
            std::env::vars_os(),
            config_path,
            hosted::console(),
        )
    })
}

/// Runs the command of the command line.
fn run(config_path: &Path) -> Result<u8, AppError> {
    #[cfg(windows)]
    if let Some(result) = service(config_path) {
        return result;
    }
    app::run(
        std::env::args_os().skip(1),
        std::env::vars_os(),
        config_path,
        console::standard(),
    )
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = helper() {
        return code;
    }
    let config_path = config_path_from(std::env::var_os("OPENRUNNER_CONFIG"));
    match run(&config_path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_path_from_uses_default_when_missing_or_empty_and_honors_override() {
        assert_eq!(config_path_from(None), Path::new(DEFAULT_CONFIG_PATH));
        assert_eq!(
            config_path_from(Some(OsString::new())),
            Path::new(DEFAULT_CONFIG_PATH)
        );
        assert_eq!(
            config_path_from(Some(OsString::from("/tmp/custom-openrunner.toml"))),
            Path::new("/tmp/custom-openrunner.toml")
        );
    }
}
