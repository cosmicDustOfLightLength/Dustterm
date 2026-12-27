//! Command line check of the configuration; it does not start the program.

use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
};

use dustterm_application::preferences::ConfigurationValidationScope;
use dustterm_infrastructure::configuration::ConfigurationStore;

const VALIDATE_CONFIG_ARGUMENT: &str = "--validate-config";
const INVALID_REPORT_EXIT_CODE: i32 = 1;
const COMMAND_ERROR_EXIT_CODE: i32 = 2;

pub(crate) fn run_from_args<I>(arguments: I) -> Option<i32>
where
    I: IntoIterator<Item = OsString>,
{
    match parse_root_argument(arguments) {
        None => None,
        Some(Err(())) => {
            eprintln!("Usage: dustterm --validate-config <root>");
            Some(COMMAND_ERROR_EXIT_CODE)
        }
        Some(Ok(root)) => Some(run_validation(&root)),
    }
}

fn parse_root_argument<I>(arguments: I) -> Option<Result<PathBuf, ()>>
where
    I: IntoIterator<Item = OsString>,
{
    let mut arguments = arguments.into_iter();
    let command = arguments.next()?;
    if command.as_os_str() != OsStr::new(VALIDATE_CONFIG_ARGUMENT) {
        return None;
    }

    let Some(root) = arguments.next() else {
        return Some(Err(()));
    };
    if root.is_empty() || arguments.next().is_some() {
        return Some(Err(()));
    }
    Some(Ok(PathBuf::from(root)))
}

fn run_validation(root: &Path) -> i32 {
    let report = match ConfigurationStore::validate_root(root, ConfigurationValidationScope::All) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("The configuration check could not finish: {error}");
            return COMMAND_ERROR_EXIT_CODE;
        }
    };

    let valid = report.valid;
    let stdout = io::stdout();
    let mut output = stdout.lock();
    if let Err(error) = serde_json::to_writer_pretty(&mut output, &report) {
        eprintln!("Could not write the configuration check report: {error}");
        return COMMAND_ERROR_EXIT_CODE;
    }
    if let Err(error) = writeln!(output) {
        eprintln!("Could not write the configuration check report: {error}");
        return COMMAND_ERROR_EXIT_CODE;
    }

    if valid { 0 } else { INVALID_REPORT_EXIT_CODE }
}

#[cfg(test)]
#[path = "../tests/support/configuration_validation_unit.rs"]
mod tests;
