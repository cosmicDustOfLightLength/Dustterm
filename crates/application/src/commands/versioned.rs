//! Use cases for snippets and workflows stored in files, with revisions.

use dustterm_domain::{
    commands::{
        CommandWorkflow, SnippetDefinition, WorkflowStepInput, WorkflowUpdateRequest,
        validate_workflow,
    },
    preferences::ConfigRevision,
};

use super::{AppError, AppResult, CommandsService, apply_workflow_update, validate_catalog_id};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionedCommandDefinition<T> {
    pub definition: T,
    pub revision: Option<ConfigRevision>,
}

impl CommandsService {
    pub async fn get_user_snippet_versioned(
        &self,
        snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>> {
        validate_catalog_id(&snippet_id)?;
        self.snippets.get_user_versioned(snippet_id).await
    }

    pub async fn save_snippet_versioned(
        &self,
        definition: SnippetDefinition,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        validate_catalog_id(&definition.id)?;
        definition
            .validate()
            .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
        self.snippets
            .save_user_versioned(definition, expected_revision)
            .await
    }

    pub async fn delete_snippet_versioned(
        &self,
        snippet_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        validate_catalog_id(&snippet_id)?;
        self.snippets
            .delete_user_versioned(snippet_id, expected_revision)
            .await
    }

    pub async fn get_workflow_versioned(
        &self,
        workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>> {
        validate_catalog_id(&workflow_id)?;
        self.workflows.get_versioned(workflow_id).await
    }

    pub async fn save_workflow_versioned(
        &self,
        workflow: CommandWorkflow,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        validate_catalog_id(&workflow.id)?;
        validate_workflow_definition(&workflow)?;
        self.workflows
            .save_versioned(workflow, expected_revision)
            .await
    }

    pub async fn update_workflow_versioned(
        &self,
        request: WorkflowUpdateRequest,
        expected_revision: ConfigRevision,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        validate_catalog_id(&request.id)?;
        validate_workflow(
            &request.title,
            request.description.as_deref(),
            &request.tags,
            &request.steps,
        )
        .map_err(|_| AppError::invalid("The workflow definition failed validation"))?;
        let current = self
            .workflows
            .get_versioned(request.id.clone())
            .await?
            .ok_or_else(|| AppError::not_found("The workflow does not exist"))?;
        if current.revision.as_ref() != Some(&expected_revision) {
            return Err(AppError::conflict(
                "The workflow was changed by another action; reload it before saving",
            ));
        }
        if request.steps.iter().any(|input| {
            input
                .id
                .as_deref()
                .is_some_and(|id| !current.definition.steps.iter().any(|step| step.id == id))
        }) {
            return Err(AppError::invalid("The workflow step identifier does not belong to the current definition"));
        }
        let workflow = apply_workflow_update(current.definition, request)?;
        self.workflows
            .save_versioned(workflow, Some(expected_revision))
            .await
    }

    pub async fn delete_workflow_versioned(
        &self,
        workflow_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        validate_catalog_id(&workflow_id)?;
        self.workflows
            .delete_versioned(workflow_id, expected_revision)
            .await
    }
}

fn validate_workflow_definition(workflow: &CommandWorkflow) -> AppResult<()> {
    let steps = workflow
        .steps
        .iter()
        .map(|step| WorkflowStepInput {
            id: Some(step.id.clone()),
            title: step.title.clone(),
            command: step.command.clone(),
            description: step.description.clone(),
            scope: step.scope,
            requires_confirmation: step.requires_confirmation,
        })
        .collect::<Vec<_>>();
    validate_workflow(
        &workflow.title,
        workflow.description.as_deref(),
        &workflow.tags,
        &steps,
    )
    .map_err(|_| AppError::invalid("The workflow definition failed validation"))
}
