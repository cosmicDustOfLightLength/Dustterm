//! File format v1 of `workflows/*.toml`.

use std::path::Path;

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{VersionedCommandDefinition, WorkflowRepository},
};
use dustterm_domain::commands::{
    CommandWorkflow, CommandWorkflowStep, WorkflowListRequest, WorkflowScope,
};
use dustterm_domain::preferences::ConfigRevision;
use serde::{Deserialize, Serialize};

use super::catalog::{FileCommandCatalogRepository, document_id};

const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkflowTomlDocument {
    schema_version: u32,
    id: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    scope: WorkflowScope,
    #[serde(default)]
    steps: Vec<WorkflowStepTomlDocument>,
    #[serde(default)]
    sort_order: i64,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkflowStepTomlDocument {
    id: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    command: String,
    #[serde(default)]
    scope: Option<WorkflowScope>,
    #[serde(default)]
    requires_confirmation: bool,
    #[serde(default)]
    sort_order: i64,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl FileCommandCatalogRepository {
    fn list_workflows(&self, request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>> {
        let _lock = self.lock()?;
        let paths = self.list_paths("workflows")?;
        let mut workflows = paths
            .iter()
            .map(|path| {
                self.read_workflow(path)
                    .map(|item| item.map(|(workflow, _)| workflow))
            })
            .collect::<AppResult<Vec<_>>>()?
            .into_iter()
            .flatten()
            .filter(|workflow| workflow_matches(workflow, &request))
            .collect::<Vec<_>>();
        workflows.sort_by(|left, right| {
            left.sort_order
                .cmp(&right.sort_order)
                .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
                .then_with(|| left.id.cmp(&right.id))
        });
        workflows.truncate(100);
        Ok(workflows)
    }

    fn get_workflow(
        &self,
        id: &str,
    ) -> AppResult<
        Option<(
            CommandWorkflow,
            dustterm_domain::preferences::ConfigRevision,
        )>,
    > {
        let _lock = self.lock()?;
        let path = self.document_path("workflows", id)?;
        self.read_workflow(&path)
    }

    fn read_workflow(
        &self,
        path: &Path,
    ) -> AppResult<
        Option<(
            CommandWorkflow,
            dustterm_domain::preferences::ConfigRevision,
        )>,
    > {
        let Some((source, revision)) = self.read_document(path)? else {
            return Ok(None);
        };
        let document: WorkflowTomlDocument = toml::from_str(&source)
            .map_err(|source| AppError::infrastructure_with_source("The workflow file format is invalid", source))?;
        if document.schema_version != SCHEMA_VERSION || document.id != document_id(path)? {
            return Err(AppError::conflict(
                "The workflow version or file identifier does not match; the original file was kept",
            ));
        }
        let workflow = to_workflow(document);
        let inputs = workflow
            .steps
            .iter()
            .map(|step| dustterm_domain::commands::WorkflowStepInput {
                id: Some(step.id.clone()),
                title: step.title.clone(),
                command: step.command.clone(),
                description: step.description.clone(),
                scope: step.scope,
                requires_confirmation: step.requires_confirmation,
            })
            .collect::<Vec<_>>();
        dustterm_domain::commands::validate_workflow(
            &workflow.title,
            workflow.description.as_deref(),
            &workflow.tags,
            &inputs,
        )
        .map_err(|_| AppError::invalid("The workflow definition failed validation"))?;
        Ok(Some((workflow, revision)))
    }

    fn create_workflow(&self, workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        validate_workflow_definition(&workflow)?;
        let _lock = self.lock()?;
        let path = self.document_path("workflows", &workflow.id)?;
        if self.read_document(&path)?.is_some() {
            return Err(AppError::conflict("The workflow already exists; read its revision before updating"));
        }
        let document = WorkflowTomlDocument::new(workflow.clone(), None);
        let source = toml::to_string_pretty(&document)
            .map_err(|source| AppError::infrastructure_with_source("Serializing the workflow failed", source))?;
        self.write_document(&path, &source, None)?;
        Ok(workflow)
    }

    fn save_workflow_versioned(
        &self,
        workflow: CommandWorkflow,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        self.ensure_writable()?;
        validate_workflow_definition(&workflow)?;
        let _lock = self.lock()?;
        let path = self.document_path("workflows", &workflow.id)?;
        let previous = self.read_workflow(&path)?;
        match (&expected_revision, previous.as_ref()) {
            (None, None) => {}
            (Some(expected), Some((_, actual))) if expected == actual => {}
            _ => {
                return Err(AppError::conflict(
                    "The workflow was changed by another action; reload it before saving",
                ));
            }
        }
        let previous_document = if previous.is_some() {
            self.read_document(&path)?
                .map(|(source, _)| {
                    toml::from_str::<WorkflowTomlDocument>(&source).map_err(|source| {
                        AppError::infrastructure_with_source("The workflow file format is invalid", source)
                    })
                })
                .transpose()?
        } else {
            None
        };
        let document = WorkflowTomlDocument::new(workflow.clone(), previous_document.as_ref());
        let source = toml::to_string_pretty(&document)
            .map_err(|source| AppError::infrastructure_with_source("Serializing the workflow failed", source))?;
        let revision = self.write_document(&path, &source, expected_revision.as_ref())?;
        Ok(VersionedCommandDefinition {
            definition: workflow,
            revision: Some(revision),
        })
    }

    fn remove_workflow(&self, id: &str) -> AppResult<bool> {
        self.ensure_writable()?;
        let _lock = self.lock()?;
        let path = self.document_path("workflows", id)?;
        let revision = self.read_workflow(&path)?.map(|(_, revision)| revision);
        self.delete_document(&path, revision.as_ref())
    }

    fn remove_workflow_versioned(
        &self,
        id: &str,
        expected_revision: &ConfigRevision,
    ) -> AppResult<bool> {
        self.ensure_writable()?;
        let _lock = self.lock()?;
        let path = self.document_path("workflows", id)?;
        let Some((_, current_revision)) = self.read_workflow(&path)? else {
            return Ok(false);
        };
        if &current_revision != expected_revision {
            return Err(AppError::conflict(
                "The workflow was changed by another action; reload it before deleting",
            ));
        }
        self.delete_document(&path, Some(expected_revision))
    }
}

#[async_trait]
impl WorkflowRepository for FileCommandCatalogRepository {
    async fn list(&self, request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.list_workflows(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The workflow list task ended unexpectedly", source)
            })?
    }

    async fn get(&self, workflow_id: String) -> AppResult<Option<CommandWorkflow>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository
                .get_workflow(&workflow_id)
                .map(|item| item.map(|(workflow, _)| workflow))
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("The workflow read task ended unexpectedly", source))?
    }

    async fn save(&self, workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.create_workflow(workflow))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The workflow save task ended unexpectedly", source)
            })?
    }

    async fn delete(&self, workflow_id: String) -> AppResult<bool> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.remove_workflow(&workflow_id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The workflow delete task ended unexpectedly", source)
            })?
    }

    async fn get_versioned(
        &self,
        workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.get_workflow(&workflow_id).map(|item| {
                item.map(|(definition, revision)| VersionedCommandDefinition {
                    definition,
                    revision: Some(revision),
                })
            })
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("The workflow read task ended unexpectedly", source))?
    }

    async fn save_versioned(
        &self,
        workflow: CommandWorkflow,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.save_workflow_versioned(workflow, expected_revision)
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("The workflow save task ended unexpectedly", source))?
    }

    async fn delete_versioned(
        &self,
        workflow_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.remove_workflow_versioned(&workflow_id, &expected_revision)
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("The workflow delete task ended unexpectedly", source))?
    }
}

impl WorkflowTomlDocument {
    fn new(workflow: CommandWorkflow, previous: Option<&Self>) -> Self {
        let now = now_unix_millis();
        let steps = workflow
            .steps
            .into_iter()
            .enumerate()
            .map(|(index, step)| {
                let old = previous
                    .and_then(|document| document.steps.iter().find(|item| item.id == step.id));
                WorkflowStepTomlDocument {
                    id: step.id,
                    title: step.title,
                    description: step.description,
                    command: step.command,
                    scope: step.scope,
                    requires_confirmation: step.requires_confirmation,
                    sort_order: index as i64,
                    created_at: old.map_or_else(|| now.clone(), |item| item.created_at.clone()),
                    updated_at: now.clone(),
                }
            })
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            id: workflow.id,
            title: workflow.title,
            description: workflow.description,
            tags: workflow.tags,
            scope: workflow.scope,
            steps,
            sort_order: previous.map_or(workflow.sort_order, |document| document.sort_order),
            created_at: previous
                .map_or_else(|| now.clone(), |document| document.created_at.clone()),
            updated_at: now,
        }
    }
}

fn to_workflow(mut document: WorkflowTomlDocument) -> CommandWorkflow {
    document.steps.sort_by_key(|step| step.sort_order);
    CommandWorkflow {
        id: document.id,
        title: document.title,
        description: document.description,
        tags: document.tags,
        scope: document.scope,
        steps: document.steps.into_iter().map(to_step).collect(),
        sort_order: document.sort_order,
        created_at: document.created_at,
        updated_at: document.updated_at,
    }
}

fn to_step(step: WorkflowStepTomlDocument) -> CommandWorkflowStep {
    CommandWorkflowStep {
        id: step.id,
        title: step.title,
        command: step.command,
        description: step.description,
        scope: step.scope,
        requires_confirmation: step.requires_confirmation,
        sort_order: step.sort_order,
        created_at: step.created_at,
        updated_at: step.updated_at,
    }
}

fn validate_workflow_definition(workflow: &CommandWorkflow) -> AppResult<()> {
    let mut ids = std::collections::HashSet::with_capacity(workflow.steps.len());
    if workflow.steps.iter().any(|step| {
        step.id.is_empty()
            || step.id.chars().count() > 160
            || step.id.chars().any(char::is_control)
            || !ids.insert(step.id.as_str())
    }) {
        return Err(AppError::invalid("A workflow step identifier is invalid or duplicated"));
    }
    let inputs = workflow
        .steps
        .iter()
        .map(|step| dustterm_domain::commands::WorkflowStepInput {
            id: Some(step.id.clone()),
            title: step.title.clone(),
            command: step.command.clone(),
            description: step.description.clone(),
            scope: step.scope,
            requires_confirmation: step.requires_confirmation,
        })
        .collect::<Vec<_>>();
    dustterm_domain::commands::validate_workflow(
        &workflow.title,
        workflow.description.as_deref(),
        &workflow.tags,
        &inputs,
    )
    .map_err(|_| AppError::invalid("The workflow definition failed validation"))
}

fn workflow_matches(workflow: &CommandWorkflow, request: &WorkflowListRequest) -> bool {
    if request.scope.is_some_and(|scope| workflow.scope != scope)
        || request.tag.as_deref().is_some_and(|tag| {
            !workflow
                .tags
                .iter()
                .any(|item| item.eq_ignore_ascii_case(tag))
        })
    {
        return false;
    }
    request.query.as_deref().is_none_or(|query| {
        let query = query.to_lowercase();
        workflow.title.to_lowercase().contains(&query)
            || workflow
                .description
                .as_deref()
                .is_some_and(|text| text.to_lowercase().contains(&query))
            || workflow
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(&query))
            || workflow.steps.iter().any(|step| {
                step.title.to_lowercase().contains(&query)
                    || step.command.to_lowercase().contains(&query)
            })
    })
}

fn now_unix_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string()
}
