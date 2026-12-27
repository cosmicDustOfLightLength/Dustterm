//! Validation errors shared by value types.

use std::fmt::{Display, Formatter};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DomainError {
    EmptyIdentity,
    UnsafeIdentity,
}

impl Display for DomainError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::EmptyIdentity => "The identifier cannot be empty",
            Self::UnsafeIdentity => "The identifier cannot contain control characters",
        })
    }
}

impl std::error::Error for DomainError {}
