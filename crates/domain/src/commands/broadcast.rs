//! Explains the risk of a command sent to many terminals; asking is up to the caller.

use serde::{Deserialize, Serialize};

use super::history::CommandHistoryTarget;
use crate::identity::PaneId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BroadcastRisk {
    Batch,
    Remote,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BroadcastTarget {
    pub pane_id: PaneId,
    pub title: String,
    pub target: CommandHistoryTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BroadcastAnalysis {
    pub command: String,
    pub data: String,
    pub targets: Vec<BroadcastTarget>,
    pub risks: Vec<BroadcastRisk>,
    pub reasons: Vec<String>,
    pub requires_confirmation: bool,
}

impl BroadcastAnalysis {
    pub fn analyze(command: &str, targets: Vec<BroadcastTarget>) -> Self {
        let command = command.trim().to_owned();
        let mut risks = Vec::new();
        let mut reasons = Vec::new();
        if targets.len() > 1 {
            risks.push(BroadcastRisk::Batch);
            reasons.push(format!("Will be sent to {} panes", targets.len()));
        }
        if targets
            .iter()
            .any(|target| !matches!(&target.target, CommandHistoryTarget::Local))
        {
            risks.push(BroadcastRisk::Remote);
            reasons.push("Contains remote or device panes".to_owned());
        }
        let destructive = destructive_reasons(&command);
        if !destructive.is_empty() {
            risks.push(BroadcastRisk::Destructive);
            reasons.extend(destructive);
        }
        let requires_confirmation = !risks.is_empty();
        let data = format!("{command}\r");
        Self {
            command,
            data,
            targets,
            risks,
            reasons,
            requires_confirmation,
        }
    }

    pub fn is_sendable(&self) -> bool {
        !self.command.is_empty() && !self.targets.is_empty()
    }
}

fn destructive_reasons(command: &str) -> Vec<String> {
    let lower = command.to_ascii_lowercase();
    let checks = [
        (
            lower.contains("rm -rf") || lower.contains("rm -fr"),
            "Contains a recursive rm delete",
        ),
        (
            lower.contains("remove-item") && lower.contains("-recurse"),
            "Contains a recursive PowerShell delete",
        ),
        (lower.contains("del /s"), "Contains a Windows bulk delete"),
        (
            lower.split_whitespace().any(|part| part == "format"),
            "Contains a format command",
        ),
        (lower.contains("mkfs"), "Contains file system formatting"),
        (
            lower.contains("dd ") && lower.contains("of="),
            "Contains a raw disk write",
        ),
        (
            ["shutdown", "reboot", "poweroff", "halt"]
                .iter()
                .any(|word| lower.split_whitespace().any(|part| part == *word)),
            "Contains a shutdown or reboot command",
        ),
        (
            lower.contains("drop database") || lower.contains("truncate table"),
            "Contains a destructive database operation",
        ),
        (lower.contains("kubectl delete"), "Contains a Kubernetes delete"),
        (
            lower.contains("docker rm") || lower.contains("podman rm"),
            "Contains a container delete",
        ),
        (lower.contains("git reset --hard"), "Contains a forced Git reset"),
        (lower.contains("chmod -r 777"), "Contains a recursive permission change"),
    ];
    checks
        .iter()
        .filter_map(|(matches, reason)| matches.then_some((*reason).to_owned()))
        .collect()
}
