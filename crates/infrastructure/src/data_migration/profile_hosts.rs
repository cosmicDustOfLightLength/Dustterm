//! Turns local hosts of old profiles into separate hosts.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{DataMigrationSubsystem, RecoveryImpact},
    local_shells::{LocalShellCandidate, LocalShellDiscovery},
    preferences::DefaultLocalShellProvider,
};
use dustterm_domain::preferences::ConfigDocumentPath;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

use super::workspace::outcome::PlannerOutcome;
use super::{FileEdit, journal};
use crate::{
    configuration,
    platform::{
        default_shell::SystemDefaultLocalShellProvider, local_shells::SystemLocalShellDiscovery,
    },
    vault::profile_migration,
};

const MAX_PROFILE_COUNT: usize = 16_384;

#[derive(Deserialize)]
struct LegacyProfile {
    id: String,
    name: String,
    shell: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    sidebar_group_id: Option<String>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
    #[serde(skip)]
    source: Vec<u8>,
    #[serde(skip)]
    had_group_field: bool,
}

impl Drop for LegacyProfile {
    fn drop(&mut self) {
        for value in self.env.values_mut() {
            value.zeroize();
        }
        self.source.zeroize();
    }
}

#[derive(Serialize)]
struct LocalHostDocument<'a> {
    schema_version: u8,
    protocol: &'static str,
    id: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<&'a str>,
    sort_order: i64,
    created_at: &'a str,
    updated_at: &'a str,
    migration_origin: &'a str,
    local: LocalHostFields<'a>,
}

#[derive(Serialize)]
struct LocalHostFields<'a> {
    shell: &'a str,
    args: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment_ref: Option<&'a str>,
}

#[derive(Deserialize)]
struct ExistingLocalHost {
    id: String,
    protocol: String,
    name: String,
    group_id: Option<String>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
    migration_origin: Option<String>,
    local: ExistingLocalFields,
}

#[derive(Deserialize)]
struct ExistingLocalFields {
    shell: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    environment_ref: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ProfileHostMode {
    InPlace { create_missing: bool },
    ExternalImport,
}

pub(super) struct ProfileHostPlan {
    #[allow(dead_code)]
    pub(super) mapping: BTreeMap<String, String>,
    pub(super) edits: Vec<FileEdit>,
}

pub(super) struct ProfileHostSalvagePlan {
    pub(super) mapping: BTreeMap<String, String>,
    pub(super) outcome: PlannerOutcome,
}

#[derive(Serialize)]
struct InitialProfileDocument<'a> {
    schema_version: u8,
    id: &'a str,
    name: &'a str,
    shell: &'a str,
    args: Vec<&'a str>,
    is_default: bool,
    sort_order: i64,
    created_at: &'a str,
    updated_at: &'a str,
}

pub(super) fn plan_initial_profiles() -> AppResult<Vec<FileEdit>> {
    let candidates = SystemLocalShellDiscovery::new().discover(&CancellationToken::new())?;
    let candidates = candidates
        .into_iter()
        .filter(|candidate| {
            candidate.program().to_str().is_some()
                && candidate
                    .args()
                    .iter()
                    .all(|argument| argument.to_str().is_some())
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let default_program = SystemDefaultLocalShellProvider::new()
        .resolve_default()?
        .program;
    let default_ix = candidates
        .iter()
        .position(|candidate| programs_match(candidate, &default_program))
        .unwrap_or(0);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AppError::infrastructure("The system clock is invalid for initializing the profile"))?
        .as_secs()
        .to_string();
    let mut edits = Vec::with_capacity(candidates.len());
    for (ix, candidate) in candidates.iter().enumerate() {
        let id = candidate.standard_profile_id();
        let shell = candidate
            .program()
            .to_str()
            .ok_or_else(|| AppError::invalid("The system shell path cannot be represented"))?;
        let args = candidate
            .args()
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .ok_or_else(|| AppError::invalid("A system shell argument cannot be represented"))
            })
            .collect::<AppResult<Vec<_>>>()?;
        let document = InitialProfileDocument {
            schema_version: 1,
            id: &id,
            name: candidate.display_name(),
            shell,
            args,
            is_default: ix == default_ix,
            sort_order: i64::try_from(ix).map_err(|_| AppError::invalid("There are too many system shells"))?,
            created_at: &timestamp,
            updated_at: &timestamp,
        };
        let source = toml::to_string_pretty(&document)
            .map_err(|_| AppError::invalid("The system profile cannot be encoded"))?;
        let path = ConfigDocumentPath::Profile(id);
        configuration::validate_current_configuration_document(&path, &source)?;
        edits.push(FileEdit {
            relative_path: path
                .relative_path()
                .map_err(|_| AppError::invalid("The system profile ID is invalid"))?,
            before: None,
            after: source.into_bytes(),
        });
    }
    Ok(edits)
}

fn programs_match(candidate: &LocalShellCandidate, default: &std::ffi::OsStr) -> bool {
    let candidate = candidate.program().to_string_lossy();
    let default = default.to_string_lossy();
    if cfg!(windows) {
        candidate.eq_ignore_ascii_case(&default)
    } else {
        candidate == default
    }
}

pub(super) fn plan_profile_hosts(
    source_root: &Path,
    target_root: &Path,
    vault_edits: &mut Vec<FileEdit>,
    imported_groups: &BTreeSet<String>,
    mode: ProfileHostMode,
) -> AppResult<ProfileHostPlan> {
    let plan = plan_profile_hosts_internal(
        source_root,
        target_root,
        vault_edits,
        imported_groups,
        mode,
        false,
    )?;
    if !plan.outcome.quarantine.is_empty() {
        return Err(AppError::conflict(
            "The profile or host group migration has damaged items that cannot be isolated automatically",
        ));
    }
    Ok(ProfileHostPlan {
        mapping: plan.mapping,
        edits: plan.outcome.edits,
    })
}

pub(super) fn plan_profile_hosts_outcome(
    source_root: &Path,
    target_root: &Path,
    vault_edits: &mut Vec<FileEdit>,
    imported_groups: &BTreeSet<String>,
    mode: ProfileHostMode,
) -> AppResult<ProfileHostSalvagePlan> {
    plan_profile_hosts_internal(
        source_root,
        target_root,
        vault_edits,
        imported_groups,
        mode,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_profile_hosts_internal(
    source_root: &Path,
    target_root: &Path,
    vault_edits: &mut Vec<FileEdit>,
    imported_groups: &BTreeSet<String>,
    mode: ProfileHostMode,
    salvage: bool,
) -> AppResult<ProfileHostSalvagePlan> {
    let mut outcome = PlannerOutcome::new();
    let mut profiles = if salvage {
        read_legacy_profiles_salvage(source_root, &mut outcome)
    } else {
        read_legacy_profiles(source_root)?
    };
    let source_identity = source_identity(source_root)?;
    let (mut groups, quarantined_hosts) = if salvage {
        let groups = group_ids_salvage(target_root, &mut outcome);
        let quarantined_hosts = scan_corrupt_host_files(target_root, &mut outcome);
        (groups, quarantined_hosts)
    } else {
        (group_ids(target_root)?, BTreeSet::new())
    };
    groups.extend(imported_groups.iter().cloned());
    if salvage {
        for profile in &mut profiles {
            if profile
                .sidebar_group_id
                .as_ref()
                .is_some_and(|id| !groups.contains(id))
            {
                profile.sidebar_group_id = None;
                outcome.push_issue(
                    "dangling_profile_group_cleared",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::Notice,
                    Some(format!("profiles/{}.toml", profile.id)),
                    Some("The profile refers to a missing host group; the reference was cleared".to_owned()),
                );
            }
        }
    }
    if profiles.is_empty() {
        return Ok(ProfileHostSalvagePlan {
            mapping: BTreeMap::new(),
            outcome,
        });
    }
    let mut occupied = existing_host_paths(target_root)?;
    let existing_hosts = existing_migrated_hosts(&occupied, &quarantined_hosts)?;
    let normalized_vault = vault_edits.first().map(|edit| edit.after.as_slice());
    let mut mapping = BTreeMap::new();
    let mut create = Vec::new();
    for profile in &profiles {
        let origin = migration_origin(&source_identity, &profile.id);
        let matching = existing_hosts.get(&origin);
        if matches!(mode, ProfileHostMode::ExternalImport)
            && let Some(hosts) = matching
        {
            for host in hosts {
                if !host_matches_profile(target_root, host, profile, normalized_vault)? {
                    return Err(AppError::conflict("The migrated local host was changed; the import did not overwrite it"));
                }
            }
        }
        if let Some(host) = matching.and_then(|hosts| hosts.first()) {
            if mapping
                .insert(profile.id.clone(), host.id.clone())
                .is_some()
            {
                return Err(AppError::conflict("An old profile ID is duplicated; nothing was migrated"));
            }
            continue;
        }
        if matches!(
            mode,
            ProfileHostMode::InPlace {
                create_missing: false
            }
        ) {
            continue;
        }
        if !salvage
            && profile
                .sidebar_group_id
                .as_ref()
                .is_some_and(|id| !groups.contains(id))
        {
            return Err(AppError::conflict("The local host's old group does not exist; nothing was migrated"));
        }
        let base = format!("local-{}", journal::sha256(profile.id.as_bytes()));
        let mut suffix = 0usize;
        let host_id = loop {
            let candidate = if suffix == 0 {
                base.clone()
            } else {
                format!("{base}-{suffix}")
            };
            if !occupied.contains_key(&candidate.to_ascii_lowercase()) {
                break candidate;
            }
            suffix = suffix
                .checked_add(1)
                .ok_or_else(|| AppError::conflict("A local host ID could not be assigned"))?;
            if suffix > MAX_PROFILE_COUNT {
                return Err(AppError::conflict("Too many local host ID conflicts"));
            }
        };
        if mapping
            .insert(profile.id.clone(), host_id.clone())
            .is_some()
        {
            return Err(AppError::conflict("An old profile ID is duplicated; nothing was migrated"));
        }
        occupied.insert(
            host_id.to_ascii_lowercase(),
            target_root.join("hosts").join(format!("{host_id}.toml")),
        );
        create.push((profile, host_id, origin));
    }

    let environments = create
        .iter()
        .map(|(profile, host_id, _)| (host_id.clone(), &profile.env))
        .collect::<BTreeMap<_, _>>();
    let sealed =
        profile_migration::seal_profile_environments(target_root, &environments, normalized_vault)
            .map_err(|source| {
                AppError::infrastructure_with_source("Sealing the local host environment failed", source)
            })?;
    let mut references = BTreeMap::new();
    if let Some(sealed) = sealed {
        if !salvage && !sealed.failed.is_empty() {
            return Err(AppError::conflict(
                "Encrypting some profile environment variables failed; the strict import did not run",
            ));
        }
        if salvage {
            for host_id in &sealed.failed {
                if let Some((profile, _, _)) = create.iter().find(|(_, id, _)| id == host_id) {
                    outcome.push_issue(
                        "profile_environment_seal_failed",
                        DataMigrationSubsystem::Configuration,
                        RecoveryImpact::Notice,
                        Some(format!("profiles/{}.toml", profile.id)),
                        Some("Encrypting a profile environment variable failed; the credential reference was skipped and the host configuration kept".to_owned()),
                    );
                }
            }
        }
        references = sealed.references;
        let has_new_entries = !references.is_empty() || sealed.new_key.is_some();
        if has_new_entries || sealed.failed.is_empty() {
            vault_edits.clear();
            if let Some(key) = sealed.new_key {
                vault_edits.push(FileEdit {
                    relative_path: PathBuf::from("secrets/vault-key.toml"),
                    before: None,
                    after: key.as_slice().to_vec(),
                });
            }
            vault_edits.push(FileEdit {
                relative_path: PathBuf::from("secrets/vault.toml"),
                before: sealed.vault_before.as_ref().map(|bytes| bytes.to_vec()),
                after: sealed.vault_after,
            });
        }
    }

    let mut edits = Vec::with_capacity(create.len() + profiles.len());
    for (profile, host_id, origin) in create {
        let document = LocalHostDocument {
            schema_version: 3,
            protocol: "local",
            id: &host_id,
            name: &profile.name,
            group_id: profile.sidebar_group_id.as_deref(),
            sort_order: profile.sort_order,
            created_at: &profile.created_at,
            updated_at: &profile.updated_at,
            migration_origin: &origin,
            local: LocalHostFields {
                shell: &profile.shell,
                args: &profile.args,
                cwd: profile.cwd.as_deref(),
                environment_ref: references.get(&host_id).map(String::as_str),
            },
        };
        let after = toml::to_string_pretty(&document)
            .map_err(|_| AppError::invalid("The local host snapshot could not be encoded"))?;
        let path = ConfigDocumentPath::Host(host_id);
        configuration::validate_current_configuration_document(&path, &after)?;
        edits.push(FileEdit {
            relative_path: path
                .relative_path()
                .map_err(|_| AppError::invalid("The local host ID is not valid"))?,
            before: None,
            after: after.into_bytes(),
        });
    }
    if matches!(mode, ProfileHostMode::InPlace { .. }) {
        for profile in &profiles {
            if profile.sidebar_group_id.is_none() && !profile.had_group_field {
                let path = ConfigDocumentPath::Profile(profile.id.clone());
                edits.push(FileEdit {
                    relative_path: path
                        .relative_path()
                        .map_err(|_| AppError::invalid("The profile ID is invalid"))?,
                    before: Some(profile.source.clone()),
                    after: profile.source.clone(),
                });
            }
        }
    }
    outcome.edits.extend(edits);
    Ok(ProfileHostSalvagePlan { mapping, outcome })
}
pub(super) fn profiles_require_credentials(root: &Path) -> bool {
    match read_legacy_profiles(root) {
        Ok(profiles) => profiles.iter().any(|profile| !profile.env.is_empty()),
        Err(_) => fs::read_dir(root.join("profiles"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.path().extension() == Some(OsStr::new("toml")))
            })
            .unwrap_or(false),
    }
}

fn read_legacy_profiles(root: &Path) -> AppResult<Vec<LegacyProfile>> {
    let directory = root.join("profiles");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(AppError::conflict("The profile directory cannot be read safely")),
    }
    let mut entries = fs::read_dir(&directory)
        .map_err(|source| AppError::infrastructure_with_source("Reading the profile directory failed", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| AppError::infrastructure_with_source("Reading the profile list failed", source))?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut profiles = Vec::new();
    for entry in entries {
        if entry.path().extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if profiles.len() >= MAX_PROFILE_COUNT {
            return Err(AppError::invalid("The number of profiles exceeds the migration limit"));
        }
        let file_type = entry
            .file_type()
            .map_err(|_| AppError::conflict("The profile path cannot be read"))?;
        if file_type.is_symlink() || !file_type.is_file() {
            return Err(AppError::conflict("Profile migration accepts only regular files"));
        }
        let file_name = entry
            .file_name()
            .into_string()
            .map_err(|_| AppError::invalid("The profile file name is invalid"))?;
        let id = Path::new(&file_name)
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| AppError::invalid("The profile file name is invalid"))?;
        let path = ConfigDocumentPath::Profile(id.to_owned());
        if path
            .relative_path()
            .map_err(|_| AppError::invalid("The profile ID is invalid"))?
            != PathBuf::from("profiles").join(&file_name)
        {
            return Err(AppError::invalid("The profile file name does not match its ID"));
        }
        let mut source =
            zeroize::Zeroizing::new(fs::read(entry.path()).map_err(|source| {
                AppError::infrastructure_with_source("Reading the profile failed", source)
            })?);
        if source.len() > 16 * 1024 * 1024 {
            return Err(AppError::invalid("The profile file exceeds the migration limit"));
        }
        let text = std::str::from_utf8(source.as_slice())
            .map_err(|_| AppError::invalid("The profile is not valid UTF-8"))?;
        let mut profile: LegacyProfile =
            toml::from_str(text).map_err(|_| AppError::invalid("The profile structure is invalid"))?;
        if profile.id != id {
            return Err(AppError::invalid("The profile file name does not match its ID"));
        }
        let mut template = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| AppError::invalid("The profile structure is invalid"))?;
        profile.had_group_field = template.remove("sidebar_group_id").is_some();
        configuration::validate_current_configuration_document(&path, &template.to_string())?;
        profile.source = source.to_vec();
        profiles.push(profile);
        source.zeroize();
    }
    Ok(profiles)
}

fn read_legacy_profiles_salvage(root: &Path, outcome: &mut PlannerOutcome) -> Vec<LegacyProfile> {
    let directory = root.join("profiles");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        _ => {
            outcome.push_issue(
                "unsafe_profile_directory",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some("profiles".to_owned()),
                Some("The profile directory is not a safe directory; it was skipped".to_owned()),
            );
            return Vec::new();
        }
    }
    let mut entries = match fs::read_dir(&directory) {
        Ok(entries) => entries.filter_map(Result::ok).collect::<Vec<_>>(),
        Err(_) => {
            outcome.push_issue(
                "unsafe_profile_directory",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some("profiles".to_owned()),
                Some("The profile directory cannot be read".to_owned()),
            );
            return Vec::new();
        }
    };
    entries.sort_by_key(|entry| entry.file_name());
    let mut profiles = Vec::new();
    for entry in entries {
        if entry.path().extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if profiles.len() >= MAX_PROFILE_COUNT {
            outcome.push_issue(
                "profile_limit_exceeded",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some("profiles".to_owned()),
                Some("The number of profiles exceeds the migration limit; the remaining files were skipped".to_owned()),
            );
            break;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let relative = PathBuf::from("profiles").join(&file_name);
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() || !file_type.is_file() {
            outcome.push_issue(
                "unsafe_profile_path",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some(relative_text),
                Some("The profile path contains a link or a non-regular file; it was skipped".to_owned()),
            );
            continue;
        }
        let mut corrupt = false;
        let profile = (|| -> AppResult<Option<LegacyProfile>> {
            let metadata = fs::symlink_metadata(entry.path()).map_err(|source| {
                AppError::infrastructure_with_source("Reading the profile metadata failed", source)
            })?;
            if metadata.len() > 16 * 1024 * 1024 {
                return Ok(None);
            }
            let source = zeroize::Zeroizing::new(fs::read(entry.path()).map_err(|source| {
                AppError::infrastructure_with_source("Reading the profile failed", source)
            })?);
            let id = Path::new(&file_name)
                .file_stem()
                .and_then(OsStr::to_str)
                .ok_or_else(|| AppError::invalid("The profile file name is invalid"))?;
            let path = ConfigDocumentPath::Profile(id.to_owned());
            if path
                .relative_path()
                .map_err(|_| AppError::invalid("The profile ID is invalid"))?
                != relative
            {
                return Err(AppError::invalid("The profile file name does not match its ID"));
            }
            let text = std::str::from_utf8(source.as_slice())
                .map_err(|_| AppError::invalid("The profile is not valid UTF-8"))?;
            let mut profile: LegacyProfile =
                toml::from_str(text).map_err(|_| AppError::invalid("The profile structure is invalid"))?;
            if profile.id != id {
                return Err(AppError::invalid("The profile file name does not match its ID"));
            }
            let mut template = text
                .parse::<toml_edit::DocumentMut>()
                .map_err(|_| AppError::invalid("The profile structure is invalid"))?;
            profile.had_group_field = template.remove("sidebar_group_id").is_some();
            configuration::validate_current_configuration_document(&path, &template.to_string())?;
            profile.source = source.to_vec();
            Ok(Some(profile))
        })();
        let profile = match profile {
            Ok(Some(profile)) => Some(profile),
            Ok(None) | Err(_) => {
                corrupt = true;
                None
            }
        };
        if let Some(profile) = profile {
            profiles.push(profile);
        }
        if corrupt {
            outcome.push_quarantine(
                DataMigrationSubsystem::Configuration,
                relative,
                "corrupt_profile",
                RecoveryImpact::Notice,
                Some("The profile cannot be parsed or does not match the current format; it was archived".to_owned()),
                true,
            );
        }
    }
    profiles
}

fn group_ids_salvage(root: &Path, outcome: &mut PlannerOutcome) -> BTreeSet<String> {
    let directory = root.join("hosts");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return BTreeSet::new(),
        _ => {
            outcome.push_issue(
                "unsafe_host_directory",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some("hosts".to_owned()),
                Some("The host directory is not a safe directory; it was skipped".to_owned()),
            );
            return BTreeSet::new();
        }
    }
    let relative = PathBuf::from("hosts/groups.toml");
    let path = root.join(&relative);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return BTreeSet::new(),
        Err(_) => {
            outcome.push_issue(
                "unsafe_host_groups_path",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some("hosts/groups.toml".to_owned()),
                Some("The host group path cannot be read".to_owned()),
            );
            return BTreeSet::new();
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        outcome.push_issue(
            "unsafe_host_groups_path",
            DataMigrationSubsystem::Configuration,
            RecoveryImpact::Notice,
            Some("hosts/groups.toml".to_owned()),
            Some("The host group path is not a regular file that can be archived safely".to_owned()),
        );
        return BTreeSet::new();
    }
    let valid = metadata.len() <= 16 * 1024 * 1024
        && fs::read(&path).ok().is_some_and(|bytes| {
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return false;
            };
            configuration::validate_current_configuration_document(
                &ConfigDocumentPath::HostGroups,
                text,
            )
            .is_ok()
                && toml::from_str::<toml::Value>(text).is_ok()
        });
    if !valid {
        outcome.push_quarantine(
            DataMigrationSubsystem::Configuration,
            relative,
            "corrupt_host_groups",
            RecoveryImpact::Notice,
            Some("The host group file cannot be parsed or does not match the current format; it was archived".to_owned()),
            true,
        );
        return BTreeSet::new();
    }
    let Ok(bytes) = fs::read(&path) else {
        return BTreeSet::new();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return BTreeSet::new();
    };
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return BTreeSet::new();
    };
    value
        .get("groups")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| {
            group
                .get("id")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

fn scan_corrupt_host_files(root: &Path, outcome: &mut PlannerOutcome) -> BTreeSet<PathBuf> {
    let mut quarantined = BTreeSet::new();
    let directory = root.join("hosts");
    let Ok(metadata) = fs::symlink_metadata(&directory) else {
        return quarantined;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return quarantined;
    }
    let Ok(entries) = fs::read_dir(&directory) else {
        return quarantined;
    };
    let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if entry.file_name() == OsStr::new("groups.toml") {
            continue;
        }
        let Some(file_name) = entry.file_name().into_string().ok() else {
            continue;
        };
        let relative = PathBuf::from("hosts").join(&file_name);
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() || !file_type.is_file() {
            outcome.push_issue(
                "unsafe_host_path",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some(relative_text),
                Some("The host configuration path contains a link or a non-regular file; it was skipped".to_owned()),
            );
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let corrupt = metadata.len() > 16 * 1024 * 1024
            || fs::read(&path).ok().is_none_or(|bytes| {
                std::str::from_utf8(&bytes)
                    .ok()
                    .is_none_or(|text| toml::from_str::<toml::Value>(text).is_err())
            });
        if corrupt {
            quarantined.insert(path.clone());
            outcome.push_quarantine(
                DataMigrationSubsystem::Configuration,
                relative,
                "corrupt_host_configuration",
                RecoveryImpact::Notice,
                Some("The host configuration cannot be parsed; it was archived".to_owned()),
                true,
            );
        }
    }
    quarantined
}
fn source_identity(root: &Path) -> AppResult<String> {
    let canonical = fs::canonicalize(root)
        .map_err(|source| AppError::infrastructure_with_source("Confirming the migration source failed", source))?;
    let path = canonical.to_string_lossy();
    let stable = if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.into_owned()
    };
    Ok(journal::sha256(stable.as_bytes()))
}

fn migration_origin(source_identity: &str, profile_id: &str) -> String {
    journal::sha256(format!("{source_identity}\0{profile_id}").as_bytes())
}

fn group_ids(root: &Path) -> AppResult<BTreeSet<String>> {
    let directory = root.join("hosts");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        _ => return Err(AppError::conflict("The host group directory cannot be read safely")),
    }
    let path = root.join("hosts").join("groups.toml");
    match fs::symlink_metadata(&path) {
        Ok(metadata)
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.len() <= 16 * 1024 * 1024 => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        _ => return Err(AppError::conflict("The host group file cannot be read safely")),
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the host groups failed",
                source,
            ));
        }
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| AppError::invalid("The host group is invalid"))?;
    configuration::validate_current_configuration_document(&ConfigDocumentPath::HostGroups, text)?;
    let value: toml::Value = toml::from_str(text).map_err(|_| AppError::invalid("The host group is invalid"))?;
    Ok(value
        .get("groups")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| {
            group
                .get("id")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .collect())
}

fn existing_host_paths(root: &Path) -> AppResult<BTreeMap<String, PathBuf>> {
    let directory = root.join("hosts");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        _ => return Err(AppError::conflict("The host directory cannot be read safely")),
    }
    let mut paths = BTreeMap::new();
    for entry in fs::read_dir(directory).map_err(|_| AppError::conflict("The host directory cannot be read"))?
    {
        let entry = entry.map_err(|_| AppError::conflict("The host directory cannot be read"))?;
        let path = entry.path();
        if path
            .extension()
            .and_then(OsStr::to_str)
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("toml"))
        {
            continue;
        }
        let id = path
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| AppError::invalid("The host file name is invalid"))?;
        if paths
            .insert(id.to_ascii_lowercase(), path.clone())
            .is_some()
        {
            return Err(AppError::conflict("Host IDs conflict in letter case"));
        }
    }
    Ok(paths)
}

fn existing_migrated_hosts(
    occupied: &BTreeMap<String, PathBuf>,
    quarantined_paths: &BTreeSet<PathBuf>,
) -> AppResult<BTreeMap<String, Vec<ExistingLocalHost>>> {
    let mut hosts: BTreeMap<String, Vec<ExistingLocalHost>> = BTreeMap::new();
    for (id, path) in occupied {
        if !id.starts_with("local-") {
            continue;
        }
        if quarantined_paths.contains(path) {
            continue;
        }
        let metadata =
            fs::symlink_metadata(path).map_err(|_| AppError::conflict("The host file changed"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        if metadata.len() > 16 * 1024 * 1024 {
            return Err(AppError::invalid("The host file exceeds the migration limit"));
        }
        let source =
            fs::read_to_string(path).map_err(|_| AppError::conflict("The host file cannot be read"))?;
        let Ok(host) = toml::from_str::<ExistingLocalHost>(&source) else {
            continue;
        };
        if host.protocol == "local"
            && let Some(origin) = host.migration_origin.clone()
        {
            hosts.entry(origin).or_default().push(host);
        }
    }
    Ok(hosts)
}

fn host_matches_profile(
    root: &Path,
    host: &ExistingLocalHost,
    profile: &LegacyProfile,
    normalized_vault: Option<&[u8]>,
) -> AppResult<bool> {
    if host.name != profile.name
        || host.group_id != profile.sidebar_group_id
        || host.sort_order != profile.sort_order
        || host.created_at != profile.created_at
        || host.updated_at != profile.updated_at
        || host.local.shell != profile.shell
        || host.local.args != profile.args
        || host.local.cwd != profile.cwd
    {
        return Ok(false);
    }
    profile_migration::profile_environment_matches(
        root,
        &host.id,
        host.local.environment_ref.as_deref(),
        &profile.env,
        normalized_vault,
    )
    .map_err(|source| AppError::infrastructure_with_source("Checking the local host environment failed", source))
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_profile_hosts_unit.rs"]
mod tests;
