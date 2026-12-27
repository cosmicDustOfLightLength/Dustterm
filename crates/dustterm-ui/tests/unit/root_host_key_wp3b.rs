
use std::sync::Mutex;

use super::{HostKeyIssue, confirmed_issue, issue_from_error};
use crate::features::connections::host_key_dialog::HostKeyDecision;
use crate::features::connections::host_key_dialog::record_and_verify_host_key as record_and_verify;
use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        ChangedHostKey, HostKeyIdentity, HostKeyStatus, KnownHostsRepository, UnknownHostKey,
    },
};
use dustterm_domain::connections::HostEndpoint;

#[derive(Default)]
struct FakeKnownHosts {
    recorded: Mutex<Vec<HostKeyIdentity>>,
    changed_on_readback: bool,
    unknown_on_write: bool,
}

#[async_trait]
impl KnownHostsRepository for FakeKnownHosts {
    async fn inspect(
        &self,
        _: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        if self.changed_on_readback {
            return Ok(HostKeyStatus::Changed {
                previous_fingerprint_sha256: "SHA256:other".into(),
            });
        }
        let recorded = self.recorded.lock().unwrap();
        Ok(if recorded.contains(identity) {
            HostKeyStatus::Known
        } else {
            HostKeyStatus::Unknown
        })
    }
    async fn record(&self, _: &HostEndpoint, _: &HostKeyIdentity) -> AppResult<()> {
        Err(AppError::conflict("Test text"))
    }
    async fn record_unknown(&self, _: &HostEndpoint, identity: &HostKeyIdentity) -> AppResult<()> {
        self.recorded
            .lock()
            .unwrap()
            .push(identity.clone());
        if self.unknown_on_write {
            Err(AppError::outcome_unknown("Test text 2"))
        } else {
            Ok(())
        }
    }
    async fn record_changed(
        &self,
        _: &HostEndpoint,
        identity: &HostKeyIdentity,
        previous: &str,
    ) -> AppResult<()> {
        assert_eq!(previous, "SHA256:old");
        self.recorded
            .lock()
            .unwrap()
            .push(identity.clone());
        Ok(())
    }
}

#[tokio::test]
async fn confirmed_host_key_is_recorded_and_verified() {
    let endpoint = HostEndpoint {
        host: "example.test".into(),
        port: 22,
        username: "user".into(),
    };
    let identity = HostKeyIdentity {
        algorithm: "ssh-ed25519".into(),
        fingerprint_sha256: "SHA256:test".into(),
        public_key_openssh: "ssh-ed25519 test".into(),
    };
    let unknown = UnknownHostKey {
        endpoint: endpoint.clone(),
        identity: identity.clone(),
    };
    let error = AppError::infrastructure_with_source(
        "Connection failed",
        AppError::infrastructure_with_source("Unknown fingerprint", unknown.clone()),
    );
    let issue = issue_from_error(&error).unwrap();
    assert!(matches!(&issue, HostKeyIssue::Unknown(found) if found == &unknown));
    let confirmed = confirmed_issue(&issue, HostKeyDecision::TrustAndContinue).unwrap();
    assert!(confirmed_issue(&issue, HostKeyDecision::Cancel).is_none());
    let store = FakeKnownHosts::default();
    record_and_verify(&store, confirmed)
        .await
        .unwrap();
    assert_eq!(store.recorded.lock().unwrap().len(), 1);
    let changed = HostKeyIssue::Changed(ChangedHostKey {
        endpoint,
        identity,
        previous_fingerprint_sha256: "SHA256:old".into(),
    });
    assert!(confirmed_issue(&changed, HostKeyDecision::Cancel).is_none());
    assert_eq!(
        changed.challenge().previous_fingerprint_sha256.as_deref(),
        Some("SHA256:old")
    );
    let changed_target = FakeKnownHosts::default();
    record_and_verify(&changed_target, &changed)
        .await
        .expect("confirmed change is stored");
    assert_eq!(changed_target.recorded.lock().unwrap().len(), 1);
    let unknown_commit = FakeKnownHosts {
        unknown_on_write: true,
        ..Default::default()
    };
    record_and_verify(&unknown_commit, confirmed)
        .await
        .unwrap();
    assert_eq!(unknown_commit.recorded.lock().unwrap().len(), 1);
    let changed_store = FakeKnownHosts {
        changed_on_readback: true,
        ..Default::default()
    };
    assert!(record_and_verify(&changed_store, confirmed).await.is_err());
}
