//! Result of each migration part. A damaged file never stops the whole migration: it is copied,
//! checked and set aside with a reason code.

use std::path::PathBuf;

use dustterm_application::data_migration::{
    DataMigrationIssue, DataMigrationNotice, DataMigrationSubsystem, RecoveryAction, RecoveryImpact,
};

use super::super::{FileEdit, recovery::QuarantineItemPlan};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PlannerCompletion {
    #[default]
    Complete,
    Deferred,
}

#[derive(Default)]
pub(crate) struct PlannerOutcome {
    pub edits: Vec<FileEdit>,
    pub quarantine: Vec<QuarantineItemPlan>,
    pub issues: Vec<DataMigrationIssue>,
    pub notices: Vec<DataMigrationNotice>,
    pub completion: PlannerCompletion,
}

impl PlannerOutcome {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push_edit(&mut self, edit: FileEdit) {
        self.edits.push(edit);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_quarantine(
        &mut self,
        subsystem: DataMigrationSubsystem,
        relative_path: impl Into<PathBuf>,
        reason_code: &str,
        impact: RecoveryImpact,
        detail: Option<String>,
        remove_after_backup: bool,
    ) {
        self.quarantine.push(QuarantineItemPlan {
            subsystem,
            relative_path: relative_path.into(),
            reason_code: reason_code.to_owned(),
            impact,
            detail,
            remove_after_backup,
        });
    }

    pub(crate) fn push_issue(
        &mut self,
        code: &str,
        subsystem: DataMigrationSubsystem,
        impact: RecoveryImpact,
        relative_path: Option<String>,
        detail: Option<String>,
    ) {
        self.issues.push(DataMigrationIssue {
            code: code.to_owned(),
            subsystem,
            impact,
            relative_path,
            auto_recoverable: true,
            detail,
            suggested_actions: vec![RecoveryAction::Retry, RecoveryAction::OpenDataDirectory],
        });
    }

    pub(crate) fn push_notice(&mut self, notice: DataMigrationNotice) {
        if !self.notices.contains(&notice) {
            self.notices.push(notice);
        }
    }

    pub(crate) fn extend(&mut self, mut other: PlannerOutcome) {
        self.edits.append(&mut other.edits);
        self.completion = self.completion.max(other.completion);
        self.issues.append(&mut other.issues);
        for notice in other.notices.drain(..) {
            self.push_notice(notice);
        }
        for plan in other.quarantine.drain(..) {
            self.push_quarantine_plan(plan);
        }
    }

    pub(crate) fn push_quarantine_plan(&mut self, plan: QuarantineItemPlan) {
        let key = plan.relative_path.to_string_lossy().replace('\\', "/");
        if self
            .quarantine
            .iter()
            .any(|existing| existing.relative_path.to_string_lossy().replace('\\', "/") == key)
        {
            return;
        }
        self.quarantine.push(plan);
    }

    pub(crate) fn require_completion(&mut self, completion: PlannerCompletion) {
        self.completion = self.completion.max(completion);
    }

    pub(crate) fn has_quarantine(&self) -> bool {
        !self.quarantine.is_empty()
    }

    pub(crate) fn dedup_quarantine(&mut self) {
        let mut unique = Vec::with_capacity(self.quarantine.len());
        for plan in self.quarantine.drain(..) {
            let key = plan.relative_path.to_string_lossy().replace('\\', "/");
            if unique.iter().all(|existing: &QuarantineItemPlan| {
                existing.relative_path.to_string_lossy().replace('\\', "/") != key
            }) {
                unique.push(plan);
            }
        }
        self.quarantine = unique;
    }
}
