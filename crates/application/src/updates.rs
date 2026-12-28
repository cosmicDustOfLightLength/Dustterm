//! New versions of the program: what the interface needs to know about them.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::AppResult;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AvailableUpdate {
    pub version: String,
    /// The changes as written on the release page; may be empty.
    pub notes: String,
    /// False when it has to be downloaded by hand: a release without a valid signature, or a
    /// program that was neither installed nor unpacked from the portable version.
    pub can_install: bool,
}

/// Bytes downloaded so far, shared with the interface.
#[derive(Clone, Debug, Default)]
pub struct DownloadProgress(Arc<AtomicU64>);

impl DownloadProgress {
    pub fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    pub fn bytes(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[async_trait]
pub trait UpdateService: Send + Sync {
    /// Only an installed or a portable program looks for updates by itself.
    fn checks_by_itself(&self) -> bool;

    fn release_page(&self) -> &'static str;

    /// `None` means that there is nothing newer. Without `now` the answer may be a day old.
    async fn check(
        &self,
        now: bool,
        cancel: CancellationToken,
    ) -> AppResult<Option<AvailableUpdate>>;

    /// Downloads the update found by `check` and compares it with the signed list.
    async fn download(
        &self,
        progress: DownloadProgress,
        cancel: CancellationToken,
    ) -> AppResult<()>;

    /// The downloaded update is installed as soon as the program has closed.
    fn install_after_exit(&self) -> AppResult<()>;
}
