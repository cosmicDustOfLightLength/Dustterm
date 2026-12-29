//! Scanning for shells only adds new templates; changes to existing ones are returned as
//! suggestions.

use std::collections::{BTreeMap, HashSet};

use tokio_util::sync::CancellationToken;

use super::{ProfileDraft, ProfileService, VersionedProfile};
use crate::{AppError, AppResult, local_shells::LocalShellCandidate};

#[derive(Clone, Debug)]
pub struct ProfileScanConflict {
    current: VersionedProfile,
    suggested: ProfileDraft,
}

impl ProfileScanConflict {
    pub fn current(&self) -> &VersionedProfile {
        &self.current
    }

    pub fn suggested(&self) -> &ProfileDraft {
        &self.suggested
    }
}

#[derive(Debug, Default)]
pub struct ProfileScanReport {
    added: usize,
    skipped: usize,
    conflicts: Vec<ProfileScanConflict>,
    stopped: Option<AppError>,
}

impl ProfileScanReport {
    pub fn added(&self) -> usize {
        self.added
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    pub fn into_review(self) -> (Vec<ProfileScanConflict>, Option<AppError>) {
        (self.conflicts, self.stopped)
    }
}

impl ProfileService {
    pub async fn rescan_system_profiles(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<ProfileScanReport> {
        let candidates = self.discover_local_shells(cancellation.clone()).await?;
        let profiles = self.list_profiles().await?;
        let (new_profiles, mut report) = plan_scan(&candidates, &profiles);
        for draft in new_profiles {
            if cancellation.is_cancelled() {
                report.stopped = Some(AppError::cancelled("The system shell scan was cancelled"));
                break;
            }
            match self.save_profile(draft, None).await {
                Ok(_) => report.added += 1,
                Err(error) => {
                    report.stopped = Some(error);
                    break;
                }
            }
        }
        Ok(report)
    }
}

fn plan_scan(
    candidates: &[LocalShellCandidate],
    profiles: &[VersionedProfile],
) -> (Vec<ProfileDraft>, ProfileScanReport) {
    let mut report = ProfileScanReport::default();
    let mut new_profiles: Vec<ProfileDraft> = Vec::new();
    let ids = candidates
        .iter()
        .map(LocalShellCandidate::standard_profile_id)
        .collect::<HashSet<_>>();
    let mut sort_order = profiles
        .iter()
        .map(|row| row.profile.sort_order)
        .max()
        .unwrap_or(-1);
    for candidate in candidates {
        let Some(shell) = candidate.program().to_str() else {
            report.skipped += 1;
            continue;
        };
        let Some(args) = candidate
            .args()
            .iter()
            .map(|arg| arg.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
        else {
            report.skipped += 1;
            continue;
        };
        let id = candidate.standard_profile_id();
        let name = candidate.display_name();
        let same_launch = |profile_shell: &str, profile_args: &[String]| {
            programs_match(profile_shell, shell) && profile_args == args
        };
        let stable = profiles.iter().find(|row| row.profile.id == id);
        let mut named = profiles
            .iter()
            .filter(|row| names_match(&row.profile.name, name));
        let matching = if stable.is_some() {
            stable
        } else if profiles
            .iter()
            .any(|row| same_launch(&row.profile.shell, &row.profile.args))
        {
            continue;
        } else {
            let first = named.next();
            if named.next().is_some() || first.is_some_and(|row| ids.contains(&row.profile.id)) {
                report.skipped += 1;
                continue;
            }
            first
        };
        if let Some(row) = matching {
            if !same_launch(&row.profile.shell, &row.profile.args) {
                report.conflicts.push(ProfileScanConflict {
                    current: row.clone(),
                    suggested: ProfileDraft {
                        icon: None,
                        id: Some(row.profile.id.clone()),
                        name: row.profile.name.clone(),
                        shell: shell.to_owned(),
                        args,
                        cwd: row.profile.cwd.clone(),
                        env: row.profile.env.clone(),
                        sidebar_group_id: None,
                        sort_order: row.profile.sort_order,
                    },
                });
            }
            continue;
        }
        if new_profiles
            .iter()
            .any(|draft| same_launch(&draft.shell, &draft.args))
        {
            continue;
        }
        if new_profiles
            .iter()
            .any(|draft| names_match(&draft.name, name))
        {
            report.skipped += 1;
            continue;
        }
        sort_order = sort_order.saturating_add(1);
        new_profiles.push(ProfileDraft {
            icon: None,
            id: Some(id),
            name: name.to_owned(),
            shell: shell.to_owned(),
            args,
            cwd: None,
            env: BTreeMap::new(),
            sidebar_group_id: None,
            sort_order,
        });
    }
    (new_profiles, report)
}

fn names_match(left: &str, right: &str) -> bool {
    left.trim().to_lowercase() == right.trim().to_lowercase()
}

fn programs_match(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.replace('/', "\\")
            .eq_ignore_ascii_case(&right.replace('/', "\\"))
    } else {
        left == right
    }
}

#[cfg(test)]
#[path = "../../tests/unit/profile_scan.rs"]
mod tests;
