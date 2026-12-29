//! Errors of the vault, without secrets.

use std::{error::Error, fmt, io};

use dustterm_application::AppError;

use super::security_key::SecurityKeyError;

#[derive(Debug)]
pub enum VaultError {
    Io(io::Error),
    CommitNotCommitted(Box<VaultError>),
    CommitOutcomeUnknown(Box<VaultError>),
    InvalidData,
    MissingKey,
    KeyMismatch,
    MissingEntry,
    UnsafePath,
    ExportTargetExists,
    ExportTargetMissing,
    RecoveryRequired,
    LockUnavailable,
    /// The master password, the security key or the recovery code is needed first.
    Locked,
    /// The recovery code (or the secret of the security key) does not open the vault key.
    WrongUnlockSecret,
    /// Not possible while the vault is protected.
    Protected,
    /// The user closed the question about the master password.
    PasswordNotGiven,
    /// The new master password is too weak; the text tells why.
    WeakPassword(&'static str),
    SecurityKey(SecurityKeyError),
}

impl fmt::Display for VaultError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Io(_) => "vault storage I/O failed",
            Self::CommitNotCommitted(_) => "vault change was not committed",
            Self::CommitOutcomeUnknown(_) => "vault commit outcome is unknown",
            Self::InvalidData => "vault data is invalid",
            Self::MissingKey => "vault key is missing",
            Self::KeyMismatch => "vault key does not match encrypted entries",
            Self::MissingEntry => "vault entry is missing",
            Self::UnsafePath => "vault path is not a regular file",
            Self::ExportTargetExists => "vault key export destination already exists",
            Self::ExportTargetMissing => "vault key export destination does not exist",
            Self::RecoveryRequired => "vault transaction recovery is required",
            Self::LockUnavailable => "vault storage lock is unavailable",
            Self::Locked => "vault is locked",
            Self::WrongUnlockSecret => "vault key cannot be opened with this secret",
            Self::Protected => "vault is protected",
            Self::PasswordNotGiven => "master password was not given",
            Self::WeakPassword(_) => "master password is too weak",
            Self::SecurityKey(SecurityKeyError::Unsupported) => "security key is not supported",
            Self::SecurityKey(SecurityKeyError::Cancelled) => "security key was not used",
            Self::SecurityKey(SecurityKeyError::Failed(code)) => {
                return write!(formatter, "security key failed with code {code:#x}");
            }
        })
    }
}

impl Error for VaultError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::CommitNotCommitted(error) | Self::CommitOutcomeUnknown(error) => {
                Some(error.as_ref())
            }
            _ => None,
        }
    }
}

impl From<io::Error> for VaultError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(super) fn to_app_error(context: &'static str, error: VaultError) -> AppError {
    match error {
        error @ VaultError::CommitNotCommitted(_) => {
            AppError::conflict("The credential change was not committed; check the state and try again").with_source(error)
        }
        error @ (VaultError::ExportTargetExists | VaultError::ExportTargetMissing) => {
            AppError::conflict("The key export target state does not match the chosen overwrite mode").with_source(error)
        }
        error @ (VaultError::CommitOutcomeUnknown(_) | VaultError::RecoveryRequired) => {
            AppError::outcome_unknown_with_source(
                "The result of the credential change is unknown; check the recovery state first and do not retry",
                error,
            )
        }
        error @ VaultError::Locked => {
            AppError::conflict("The password vault is locked").with_source(error)
        }
        VaultError::WrongUnlockSecret => AppError::invalid("The recovery code is not correct"),
        error @ VaultError::Protected => {
            AppError::conflict("Turn off the vault protection first").with_source(error)
        }
        VaultError::PasswordNotGiven => AppError::cancelled(
            "The master password was not given, so the password vault stays locked",
        ),
        VaultError::WeakPassword(problem) => AppError::invalid(problem),
        VaultError::SecurityKey(SecurityKeyError::Cancelled) => AppError::cancelled(
            "The security key was not used, so the password vault stays locked",
        ),
        VaultError::SecurityKey(SecurityKeyError::Unsupported) => {
            AppError::unsupported("This system or this security key cannot protect the vault")
        }
        error @ VaultError::SecurityKey(SecurityKeyError::Failed(_)) => {
            AppError::infrastructure_with_source("The security key did not work", error)
        }
        error => AppError::infrastructure_with_source(context, error),
    }
}
