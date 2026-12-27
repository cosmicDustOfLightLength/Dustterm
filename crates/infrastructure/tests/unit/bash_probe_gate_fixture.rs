
use super::*;

impl BashProbeGate {
    pub(in crate::sessions) fn bash_for_test(pending: bool) -> Self {
        Self::bash_for_test_with_deadline(pending, false)
    }

    pub(in crate::sessions) fn bash_with_expired_probe_for_test() -> Self {
        Self::bash_for_test_with_deadline(true, true)
    }

    fn bash_for_test_with_deadline(pending: bool, expired: bool) -> Self {
        let mut editing = EditingRuntime::new(1, Some("test-nonce".to_owned()));
        editing.status = EditingStatus::Installed {
            shell: EditingShell::Bash,
            version: "5.1.0".to_owned(),
        };
        if pending {
            let (reply, _receiver) = oneshot::channel();
            let now = tokio::time::Instant::now();
            editing.pending = Some(PendingProbe {
                id: 1,
                binding: UiSessionBinding {
                    session_id: dustterm_domain::identity::SessionId::new(),
                    owner: SessionOwner::Service {
                        name: "test".to_owned(),
                    },
                    session_generation: 1,
                },
                context: TerminalCommandContextVersion {
                    session_generation: 1,
                    prompt_epoch: 0,
                    input_generation: 0,
                },
                deadline: if expired { now } else { now + PROBE_TIMEOUT },
                reply: Some(reply),
            });
        }
        Self::new(Arc::new(StdMutex::new(editing)), 1)
    }
}
