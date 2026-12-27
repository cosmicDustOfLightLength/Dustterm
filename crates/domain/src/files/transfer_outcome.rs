//! Confirmed result of a folder transfer; bytes in a temporary file do not count as a changed
//! target.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferCommitSummary {
    committed_entries: u64,
    committed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferCommitSummaryOverflow;

impl TransferCommitSummary {
    pub const fn empty() -> Self {
        Self {
            committed_entries: 0,
            committed_bytes: 0,
        }
    }

    pub fn record_confirmed_entry(
        &mut self,
        committed_bytes: u64,
    ) -> Result<(), TransferCommitSummaryOverflow> {
        let entries = self
            .committed_entries
            .checked_add(1)
            .ok_or(TransferCommitSummaryOverflow)?;
        let bytes = self
            .committed_bytes
            .checked_add(committed_bytes)
            .ok_or(TransferCommitSummaryOverflow)?;
        self.committed_entries = entries;
        self.committed_bytes = bytes;
        Ok(())
    }

    pub fn merge(&mut self, other: Self) -> Result<(), TransferCommitSummaryOverflow> {
        let entries = self
            .committed_entries
            .checked_add(other.committed_entries)
            .ok_or(TransferCommitSummaryOverflow)?;
        let bytes = self
            .committed_bytes
            .checked_add(other.committed_bytes)
            .ok_or(TransferCommitSummaryOverflow)?;
        self.committed_entries = entries;
        self.committed_bytes = bytes;
        Ok(())
    }

    pub const fn committed_entries(self) -> u64 {
        self.committed_entries
    }

    pub const fn committed_bytes(self) -> u64 {
        self.committed_bytes
    }

    pub const fn is_empty(self) -> bool {
        self.committed_entries == 0 && self.committed_bytes == 0
    }
}
