//! References to encrypted credentials.

use std::{error::Error, fmt};

use crate::{connections::CredentialRef, identity::HostId};

const REF_PREFIX: &str = "credential:kerminal";
const REF_VERSION: &str = "v1";
const MAX_COMPONENT_CHARS: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct CredentialKind(String);

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct CredentialScope(String);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CredentialMaterial {
    Password,
    PrivateKey,
    KeyPassphrase,
}

#[derive(Clone, Eq, PartialEq)]
pub struct CredentialReference {
    reference: CredentialRef,
    kind: CredentialKind,
    host_id: HostId,
    scope: CredentialScope,
    material: CredentialMaterial,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialReferenceError {
    InvalidComponent,
    InvalidFormat,
    InvalidHostId,
    InvalidMaterial,
}

impl CredentialKind {
    pub fn parse(value: &str) -> Result<Self, CredentialReferenceError> {
        validate_component(value)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl CredentialScope {
    pub fn target() -> Self {
        Self("target".to_owned())
    }

    pub fn parse(value: &str) -> Result<Self, CredentialReferenceError> {
        validate_component(value)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl CredentialMaterial {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::PrivateKey => "private-key",
            Self::KeyPassphrase => "key-passphrase",
        }
    }

    pub fn parse(value: &str) -> Result<Self, CredentialReferenceError> {
        match value {
            "password" => Ok(Self::Password),
            "private-key" => Ok(Self::PrivateKey),
            "key-passphrase" => Ok(Self::KeyPassphrase),
            _ => Err(CredentialReferenceError::InvalidMaterial),
        }
    }
}

impl CredentialReference {
    pub fn new(
        kind: CredentialKind,
        host_id: HostId,
        scope: CredentialScope,
        material: CredentialMaterial,
    ) -> Result<Self, CredentialReferenceError> {
        validate_component(host_id.as_str())?;
        let value = format!(
            "{REF_PREFIX}:{}:{}:{}:{}:{REF_VERSION}",
            kind.as_str(),
            host_id.as_str(),
            scope.as_str(),
            material.as_str()
        );
        Self::parse(CredentialRef::new(value).map_err(|_| CredentialReferenceError::InvalidFormat)?)
    }

    pub fn parse(reference: CredentialRef) -> Result<Self, CredentialReferenceError> {
        let parts = reference.as_str().split(':').collect::<Vec<_>>();
        if parts.len() != 7
            || parts[0] != "credential"
            || parts[1] != "kerminal"
            || parts[6] != REF_VERSION
        {
            return Err(CredentialReferenceError::InvalidFormat);
        }
        let kind = CredentialKind::parse(parts[2])?;
        let host_id =
            HostId::parse(parts[3]).map_err(|_| CredentialReferenceError::InvalidHostId)?;
        validate_component(host_id.as_str())?;
        let scope = CredentialScope::parse(parts[4])?;
        let material = CredentialMaterial::parse(parts[5])?;
        Ok(Self {
            reference,
            kind,
            host_id,
            scope,
            material,
        })
    }

    pub fn reference(&self) -> &CredentialRef {
        &self.reference
    }

    pub fn kind(&self) -> &CredentialKind {
        &self.kind
    }

    pub fn host_id(&self) -> &HostId {
        &self.host_id
    }

    pub fn scope(&self) -> &CredentialScope {
        &self.scope
    }

    pub const fn material(&self) -> CredentialMaterial {
        self.material
    }
}

impl fmt::Debug for CredentialReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CredentialReference([redacted])")
    }
}

impl fmt::Display for CredentialReferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidComponent => "credential reference component is invalid",
            Self::InvalidFormat => "credential reference format is invalid",
            Self::InvalidHostId => "credential host identity is invalid",
            Self::InvalidMaterial => "credential material is unsupported",
        })
    }
}

impl Error for CredentialReferenceError {}

fn validate_component(value: &str) -> Result<(), CredentialReferenceError> {
    if value.is_empty()
        || value.chars().count() > MAX_COMPONENT_CHARS
        || value.contains(':')
        || value.chars().any(char::is_control)
    {
        return Err(CredentialReferenceError::InvalidComponent);
    }
    Ok(())
}
