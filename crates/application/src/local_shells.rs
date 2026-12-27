//! Port that finds shells on this computer.

use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

const MAX_CANDIDATE_ID_CHARS: usize = 128;
const MAX_DISPLAY_NAME_CHARS: usize = 160;
const MAX_CANDIDATE_ARGUMENTS: usize = 16;
pub const MAX_LOCAL_SHELL_CANDIDATES: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct LocalShellCandidate {
    id: String,
    display_name: String,
    program: OsString,
    args: Vec<OsString>,
}

impl LocalShellCandidate {
    pub fn new(
        id: impl Into<String>,
        display_name: impl Into<String>,
        program: OsString,
        args: Vec<OsString>,
    ) -> AppResult<Self> {
        let id = id.into();
        let display_name = display_name.into();
        if id.is_empty()
            || id.len() > MAX_CANDIDATE_ID_CHARS
            || !id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "-_:".contains(character))
        {
            return Err(AppError::invalid("The identity of a local shell candidate is invalid"));
        }
        if display_name.trim().is_empty()
            || display_name.chars().count() > MAX_DISPLAY_NAME_CHARS
            || display_name.chars().any(char::is_control)
        {
            return Err(AppError::invalid("The name of a local shell candidate is invalid"));
        }
        if !Path::new(&program).is_absolute() || args.len() > MAX_CANDIDATE_ARGUMENTS {
            return Err(AppError::invalid("The start arguments of a local shell candidate are invalid"));
        }

        Ok(Self {
            id,
            display_name,
            program,
            args,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn standard_profile_id(&self) -> String {
        let mut id = String::from("standard-");
        for byte in Sha256::digest(self.id.as_bytes()) {
            use std::fmt::Write as _;
            let _ = write!(&mut id, "{byte:02x}");
        }
        id
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn program(&self) -> &OsStr {
        &self.program
    }

    pub fn args(&self) -> &[OsString] {
        &self.args
    }
}

pub trait LocalShellDiscovery: Send + Sync + 'static {
    fn discover(&self, cancellation: &CancellationToken) -> AppResult<Vec<LocalShellCandidate>>;
}

#[cfg(test)]
#[path = "../tests/unit/local_shells_contract.rs"]
mod tests;
