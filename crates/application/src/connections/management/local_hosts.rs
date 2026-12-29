//! Use cases for local hosts and their encrypted environment.

use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};

use dustterm_domain::{
    connections::{
        CredentialRef,
        credentials::{CredentialKind, CredentialMaterial, CredentialReference, CredentialScope},
    },
    identity::HostId,
    preferences::{ConfigDocumentPath, ConfigRevision},
    sessions::LocalSessionTarget,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroize;

use super::{
    CredentialCleanupStatus, HostDeletionReceipt, HostManagementService, LocalHostDraft,
    LocalHostSaveRecoveryToken, ManagedLocalHost, RecoverableLocalHostSaveOutcome,
    ReferencedCredentialBehavior,
};
use crate::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        ResolvedCredential,
        android::android_device_serial,
        credentials::{SaveCredentialRequest, SecretValue},
    },
};

const LOCAL_ENVIRONMENT_KIND: &str = "local-host";
const LOCAL_ENVIRONMENT_SCOPE: &str = "environment-";

impl HostManagementService {
    pub async fn list_local_hosts(&self) -> AppResult<Vec<ManagedLocalHost>> {
        let mut hosts = self.repository.list_local_hosts().await?;
        super::sort_local_hosts(&mut hosts);
        Ok(hosts)
    }

    pub async fn load_local_host(&self, host_id: &HostId) -> AppResult<Option<ManagedLocalHost>> {
        self.repository.load_local_host(host_id).await
    }

    pub async fn read_local_environment(
        &self,
        host: &ManagedLocalHost,
        cancel: &CancellationToken,
    ) -> AppResult<BTreeMap<String, String>> {
        let _gate = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::cancelled("Reading the local host environment was cancelled")),
            guard = self.local_host_gate.lock() => guard,
        };
        let _operation = self.repository.acquire_local_host_operation().await?;
        let current = self
            .repository
            .load_local_host(&host.id)
            .await?
            .ok_or_else(|| AppError::not_found("The local host does not exist"))?;
        if current.revision != host.revision {
            return Err(AppError::conflict("The local host changed; reload it before editing"));
        }
        self.read_local_environment_unlocked(&current, cancel).await
    }

    async fn read_local_environment_unlocked(
        &self,
        host: &ManagedLocalHost,
        cancel: &CancellationToken,
    ) -> AppResult<BTreeMap<String, String>> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Reading the local host environment was cancelled"));
        }
        let Some(reference) = host.environment_ref.as_ref() else {
            return Ok(BTreeMap::new());
        };
        validate_local_environment_reference(&host.id, reference)?;
        let resolver = self
            .local_environment_resolver
            .as_ref()
            .ok_or_else(|| AppError::unsupported("Decrypting the local host environment is unavailable"))?;
        let plaintext = match resolver.resolve(reference, cancel).await? {
            ResolvedCredential::Password(value) => value,
            _ => return Err(AppError::configuration_corrupt("The local host environment data type is invalid")),
        };
        let environment = serde_json::from_str::<BTreeMap<String, String>>(&plaintext)
            .map_err(|_| AppError::configuration_corrupt("The local host environment format is invalid"))?;
        validate_local_environment(&environment)?;
        Ok(environment)
    }

    pub async fn local_session_target(
        &self,
        host_id: &HostId,
        cancel: &CancellationToken,
    ) -> AppResult<Option<LocalSessionTarget>> {
        // A phone is not saved in any file; its terminal is `adb shell`.
        if let Some(serial) = android_device_serial(host_id.as_str()) {
            return match self.android.as_ref() {
                Some(android) => android.shell_target(&serial).map(Some),
                None => Ok(None),
            };
        }
        let _gate = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::cancelled("Reading the local host target was cancelled")),
            guard = self.local_host_gate.lock() => guard,
        };
        let _operation = self.repository.acquire_local_host_operation().await?;
        let Some(host) = self.repository.load_local_host(host_id).await? else {
            return Ok(None);
        };
        let env = self.read_local_environment_unlocked(&host, cancel).await?;
        Ok(Some(LocalSessionTarget {
            program: OsString::from(host.shell),
            args: host.args.into_iter().map(OsString::from).collect(),
            working_directory: host.cwd.map(PathBuf::from),
            environment: env
                .into_iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value)))
                .collect(),
        }))
    }

    pub async fn save_local_host_recoverable(
        &self,
        mut draft: LocalHostDraft,
        expected_revision: Option<ConfigRevision>,
        cancel: CancellationToken,
    ) -> AppResult<RecoverableLocalHostSaveOutcome> {
        let _gate = tokio::select! {
            _ = cancel.cancelled() => return Err(AppError::cancelled("Saving the local host was cancelled")),
            guard = self.local_host_gate.lock() => guard,
        };
        let _operation = self.repository.acquire_local_host_operation().await?;
        validate_local_host_draft(&draft)?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Saving the local host was cancelled"));
        }
        let host_id = draft.id.clone().unwrap_or_default();
        ConfigDocumentPath::Host(host_id.as_str().to_owned())
            .relative_path()
            .map_err(|_| AppError::invalid("The local host identifier cannot be used as a configuration file name"))?;
        draft.id = Some(host_id.clone());
        self.repository.ensure_host_writable().await?;
        if let Some(group_id) = draft.group_id.as_deref() {
            let groups = self.repository.load_groups().await?;
            if !groups.groups.iter().any(|group| group.id == group_id) {
                return Err(AppError::not_found("The local host's group does not exist"));
            }
        }
        let existing = self.repository.load_local_host(&host_id).await?;
        match (expected_revision.as_ref(), existing.as_ref()) {
            (None, None) => {}
            (Some(expected), Some(current)) if expected == &current.revision => {}
            _ => return Err(AppError::conflict("The local host changed; reload it before saving")),
        }
        let old_reference = existing.and_then(|host| host.environment_ref);
        if (!draft.env.is_empty() || old_reference.is_some()) && self.credentials.is_none() {
            return Err(AppError::unsupported("Sealing the local host environment is unavailable"));
        }
        let prepared = if !draft.env.is_empty() {
            let encoded = serde_json::to_string(&draft.env)
                .map_err(|_| AppError::invalid("The local host environment could not be encoded"))?;
            for value in draft.env.values_mut() {
                value.zeroize();
            }
            draft.env.clear();
            let scope = CredentialScope::parse(&format!(
                "{LOCAL_ENVIRONMENT_SCOPE}{}",
                Uuid::new_v4().simple()
            ))
            .map_err(|_| AppError::invalid("A local host environment reference could not be generated"))?;
            let kind = CredentialKind::parse(LOCAL_ENVIRONMENT_KIND)
                .map_err(|_| AppError::invalid("The local host environment reference is invalid"))?;
            let candidate = CredentialReference::new(
                kind.clone(),
                host_id.clone(),
                scope.clone(),
                CredentialMaterial::Password,
            )
            .map_err(|_| AppError::invalid("The local host environment reference is invalid"))?
            .reference()
            .clone();
            Some((kind, scope, candidate, SecretValue::new(encoded)))
        } else {
            None
        };
        let recovery = LocalHostSaveRecoveryToken::from_parts(
            Uuid::new_v4().to_string(),
            host_id.clone(),
            expected_revision.clone(),
            old_reference,
            prepared
                .as_ref()
                .map(|(_, _, candidate, _)| candidate.clone()),
        )?;
        if let Err(error) = self.repository.begin_local_host_recovery(&recovery).await {
            return if error.public_code() == PublicErrorCode::OutcomeUnknown {
                Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown { error, recovery })
            } else {
                Err(error)
            };
        }
        if let Some((kind, scope, candidate, secret)) = prepared {
            let credentials = self
                .credentials
                .as_ref()
                .ok_or_else(|| AppError::unsupported("Sealing the local host environment is unavailable"))?;
            let result = credentials
                .save(SaveCredentialRequest {
                    kind,
                    host_id: host_id.clone(),
                    scope,
                    material: CredentialMaterial::Password,
                    secret,
                })
                .await;
            match result {
                Ok(reference) if reference == candidate => {}
                Ok(_) => {
                    return Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                        error: AppError::outcome_unknown("The local host environment references differ; read them back first"),
                        recovery,
                    });
                }
                Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                    return Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown { error, recovery });
                }
                Err(error) if error.public_code() == PublicErrorCode::Infrastructure => {
                    return Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                        error: AppError::outcome_unknown_with_source(
                            "The local host environment save result is unknown; read it back first",
                            error,
                        ),
                        recovery,
                    });
                }
                Err(error) => {
                    return match self.repository.finish_local_host_recovery(&recovery).await {
                        Ok(()) => Err(error),
                        Err(_) => Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                            error: AppError::outcome_unknown(
                                "The cleanup of the local host recovery record is unknown; read it back first",
                            ),
                            recovery,
                        }),
                    };
                }
            }
        }
        if cancel.is_cancelled() {
            let cleanup = self
                .cleanup_local_environment(&recovery.host_id, recovery.new_reference.as_ref())
                .await;
            return if cleanup == CredentialCleanupStatus::Complete
                && self
                    .repository
                    .finish_local_host_recovery(&recovery)
                    .await
                    .is_ok()
            {
                Err(AppError::cancelled("Saving the local host was cancelled"))
            } else {
                Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                    error: AppError::outcome_unknown("The local host environment cleanup is unknown; read it back first"),
                    recovery,
                })
            };
        }
        let result = self
            .repository
            .save_local_host(
                host_id,
                draft,
                recovery.new_reference.clone(),
                expected_revision,
            )
            .await;
        match result {
            Ok(saved) => {
                let credential_cleanup = self
                    .cleanup_local_environment(&recovery.host_id, recovery.old_reference.as_ref())
                    .await;
                if credential_cleanup == CredentialCleanupStatus::Complete
                    && self
                        .repository
                        .finish_local_host_recovery(&recovery)
                        .await
                        .is_err()
                {
                    return Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                        error: AppError::outcome_unknown(
                            "The cleanup of the local host recovery record is unknown; read it back first",
                        ),
                        recovery,
                    });
                }
                Ok(RecoverableLocalHostSaveOutcome::Saved {
                    host: saved,
                    credential_cleanup,
                })
            }
            Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown { error, recovery })
            }
            Err(error) => {
                let cleanup = self
                    .cleanup_local_environment(&recovery.host_id, recovery.new_reference.as_ref())
                    .await;
                if cleanup == CredentialCleanupStatus::Complete
                    && self
                        .repository
                        .finish_local_host_recovery(&recovery)
                        .await
                        .is_ok()
                {
                    Err(error)
                } else {
                    Ok(RecoverableLocalHostSaveOutcome::OutcomeUnknown {
                        error: AppError::outcome_unknown("The local host environment cleanup is unknown; read it back first"),
                        recovery,
                    })
                }
            }
        }
    }

    pub async fn recover_unknown_local_host_save(
        &self,
        recovery: &LocalHostSaveRecoveryToken,
    ) -> AppResult<CredentialCleanupStatus> {
        let _gate = self.local_host_gate.lock().await;
        let _operation = self.repository.acquire_local_host_operation().await?;
        self.recover_local_host_save_unlocked(recovery).await
    }

    async fn recover_local_host_save_unlocked(
        &self,
        recovery: &LocalHostSaveRecoveryToken,
    ) -> AppResult<CredentialCleanupStatus> {
        let current = self
            .repository
            .load_local_host(&recovery.host_id)
            .await?
            .and_then(|host| host.environment_ref);
        let old = self
            .cleanup_local_environment(
                &recovery.host_id,
                recovery
                    .old_reference
                    .as_ref()
                    .filter(|reference| Some(*reference) != current.as_ref()),
            )
            .await;
        let new = self
            .cleanup_local_environment(
                &recovery.host_id,
                recovery
                    .new_reference
                    .as_ref()
                    .filter(|reference| Some(*reference) != current.as_ref()),
            )
            .await;
        let cleanup = match (old, new) {
            (CredentialCleanupStatus::Complete, CredentialCleanupStatus::Complete) => {
                CredentialCleanupStatus::Complete
            }
            (
                CredentialCleanupStatus::Deferred { remaining: left },
                CredentialCleanupStatus::Deferred { remaining: right },
            ) => CredentialCleanupStatus::Deferred {
                remaining: left + right,
            },
            (CredentialCleanupStatus::Deferred { remaining }, _)
            | (_, CredentialCleanupStatus::Deferred { remaining }) => {
                CredentialCleanupStatus::Deferred { remaining }
            }
        };
        if cleanup == CredentialCleanupStatus::Complete {
            self.repository.finish_local_host_recovery(recovery).await?;
        }
        Ok(cleanup)
    }

    pub async fn recover_pending_local_host_save(&self) -> AppResult<CredentialCleanupStatus> {
        let _gate = self.local_host_gate.lock().await;
        let _operation = self.repository.acquire_local_host_operation().await?;
        match self.repository.pending_local_host_recovery().await? {
            Some(token) => self.recover_local_host_save_unlocked(&token).await,
            None => Ok(CredentialCleanupStatus::Complete),
        }
    }

    pub async fn delete_local_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<HostDeletionReceipt> {
        let _gate = self.local_host_gate.lock().await;
        let _operation = self.repository.acquire_local_host_operation().await?;
        self.repository.ensure_host_writable().await?;
        let current = self
            .repository
            .load_local_host(host_id)
            .await?
            .ok_or_else(|| AppError::not_found("The local host does not exist"))?;
        if &current.revision != expected_revision {
            return Err(AppError::conflict("The local host changed; reload it before deleting"));
        }
        let recovery = LocalHostSaveRecoveryToken::from_parts(
            Uuid::new_v4().to_string(),
            host_id.clone(),
            Some(expected_revision.clone()),
            current.environment_ref.clone(),
            None,
        )?;
        self.repository.begin_local_host_recovery(&recovery).await?;
        let deleted = match self
            .repository
            .delete_local_host(host_id, expected_revision)
            .await
        {
            Ok(host) => host,
            Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                return Err(error);
            }
            Err(error) => {
                if self
                    .repository
                    .finish_local_host_recovery(&recovery)
                    .await
                    .is_err()
                {
                    return Err(AppError::outcome_unknown(
                        "The cleanup of the local host recovery record is unknown; read it back first",
                    ));
                }
                return Err(error);
            }
        };
        let credential_cleanup = self
            .cleanup_local_environment(host_id, deleted.environment_ref.as_ref())
            .await;
        if credential_cleanup == CredentialCleanupStatus::Complete {
            self.repository
                .finish_local_host_recovery(&recovery)
                .await
                .map_err(|_| {
                    AppError::outcome_unknown("The local host was deleted, but the cleanup of its recovery record is unknown")
                })?;
        }
        Ok(HostDeletionReceipt { credential_cleanup })
    }

    async fn cleanup_local_environment(
        &self,
        host_id: &HostId,
        reference: Option<&CredentialRef>,
    ) -> CredentialCleanupStatus {
        let Some(reference) = reference else {
            return CredentialCleanupStatus::Complete;
        };
        if validate_local_environment_reference(host_id, reference).is_err() {
            return CredentialCleanupStatus::Deferred { remaining: 1 };
        }
        let Some(credentials) = self.credentials.as_ref() else {
            return CredentialCleanupStatus::Deferred { remaining: 1 };
        };
        self.cleanup_credential_candidates(
            credentials,
            std::slice::from_ref(reference),
            ReferencedCredentialBehavior::Preserve,
        )
        .await
    }
}

pub fn validate_local_environment_reference(
    host_id: &HostId,
    reference: &CredentialRef,
) -> AppResult<()> {
    let parsed = CredentialReference::parse(reference.clone())
        .map_err(|_| AppError::invalid("The local host environment reference is invalid"))?;
    let suffix = parsed
        .scope()
        .as_str()
        .strip_prefix(LOCAL_ENVIRONMENT_SCOPE);
    if parsed.kind().as_str() != LOCAL_ENVIRONMENT_KIND
        || parsed.host_id() != host_id
        || parsed.material() != CredentialMaterial::Password
        || !suffix.is_some_and(|value| {
            value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err(AppError::invalid("The local host environment reference does not match the host"));
    }
    Ok(())
}

fn validate_local_host_draft(draft: &LocalHostDraft) -> AppResult<()> {
    if draft.name.trim().is_empty() || draft.name.len() > 256 || draft.name.contains('\0') {
        return Err(AppError::invalid("The local host name is empty or too long"));
    }
    if draft.shell.trim().is_empty() || draft.shell.len() > 1024 || draft.shell.contains('\0') {
        return Err(AppError::invalid("The local host shell path is empty or too long"));
    }
    if draft
        .cwd
        .as_ref()
        .is_some_and(|cwd| cwd.len() > 4096 || cwd.contains('\0'))
        || draft
            .args
            .iter()
            .any(|argument| argument.len() > 16 * 1024 || argument.contains('\0'))
    {
        return Err(AppError::invalid("The local host arguments or working directory exceed the limit"));
    }
    validate_local_environment(&draft.env)
}

fn validate_local_environment(environment: &BTreeMap<String, String>) -> AppResult<()> {
    if environment.len() > 256
        || environment.iter().any(|(key, value)| {
            key.is_empty()
                || key.len() > 1024
                || key.contains('\0')
                || key.contains('=')
                || value.len() > 16 * 1024
                || value.contains('\0')
        })
    {
        return Err(AppError::invalid("The local host environment variables exceed the limit"));
    }
    Ok(())
}
