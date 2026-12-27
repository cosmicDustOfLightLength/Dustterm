//! Ownership of a temporary connection target.

use std::{fmt, sync::Arc};

use dustterm_domain::identity::HostId;

use crate::{AppError, AppResult};

pub trait ExternalTargetLeaseOwner: Send + Sync + 'static {
    fn retain_scope(&self, host_id: &HostId) -> AppResult<()>;

    fn release_scope(&self, host_id: &HostId);
}

struct ExternalTargetLeaseScope {
    host_id: HostId,
    owner: Arc<dyn ExternalTargetLeaseOwner>,
}

impl Drop for ExternalTargetLeaseScope {
    fn drop(&mut self) {
        self.owner.release_scope(&self.host_id);
    }
}

#[derive(Clone)]
pub struct ExternalTargetLease {
    scope: Arc<ExternalTargetLeaseScope>,
}

impl ExternalTargetLease {
    pub fn new_registered(
        host_id: HostId,
        owner: Arc<dyn ExternalTargetLeaseOwner>,
    ) -> AppResult<Self> {
        if !host_id.as_str().starts_with("external:") || host_id.as_str().len() <= 9 {
            owner.release_scope(&host_id);
            return Err(AppError::infrastructure("The temporary external target identifier is invalid"));
        }
        Ok(Self {
            scope: Arc::new(ExternalTargetLeaseScope { host_id, owner }),
        })
    }

    pub fn host_id(&self) -> &HostId {
        &self.scope.host_id
    }

    pub fn retain(&self) -> AppResult<Self> {
        self.scope.owner.retain_scope(&self.scope.host_id)?;
        Ok(Self {
            scope: Arc::new(ExternalTargetLeaseScope {
                host_id: self.scope.host_id.clone(),
                owner: self.scope.owner.clone(),
            }),
        })
    }
}

impl fmt::Debug for ExternalTargetLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternalTargetLease")
            .field("host_id", self.host_id())
            .finish()
    }
}

impl PartialEq for ExternalTargetLease {
    fn eq(&self, other: &Self) -> bool {
        self.host_id() == other.host_id()
    }
}

impl Eq for ExternalTargetLease {}
