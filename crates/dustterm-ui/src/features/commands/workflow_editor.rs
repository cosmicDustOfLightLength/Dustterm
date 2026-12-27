//! Edits workflows and converts them to and from a multi-line script.

use gpui_kit::{
    AppContext as _, Context, Window,
    component::input::{InputState, TextareaState},
};
use dustterm_application::{AppError, commands::VersionedCommandDefinition};
use dustterm_domain::commands::{
    CommandWorkflow, CommandWorkflowStep, WorkflowRunState, WorkflowScope,
};

use super::{CommandsView, EditorTransition, PanelReload, WorkflowStepEditor};

impl CommandsView {
    pub(super) fn new_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow_is_new && self.selected_workflow.is_none() {
            self.show_compact_detail(super::CommandsSection::Workflows, cx);
            return;
        }
        self.show_compact_detail(super::CommandsSection::Workflows, cx);
        self.request_workflow_transition(EditorTransition::New, window, cx);
    }

    fn install_new_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workflow_editor_generation = self.workflow_editor_generation.wrapping_add(1).max(1);
        self.selected_workflow = None;
        self.configuration_conflict = None;
        self.workflow_is_new = true;
        self.workflow_run = None;
        self.workflow_progress = None;
        self.workflow_binding = None;
        self.workflow_session_info = None;
        self.workflow_attempts.clear();
        self.workflow_control = None;
        self.workflow_running = false;
        self.pending_workflow_transition = None;
        self.pending_workflow_quick_run = None;
        self.confirm_workflow_delete = false;
        self.workflow_title
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.workflow_steps = vec![new_step_editor(
            CommandWorkflowStep {
                id: self.commands.new_definition_id(),
                title: super::command_message("Step 1"),
                command: String::new(),
                description: None,
                scope: None,
                requires_confirmation: false,
                sort_order: 0,
                created_at: String::new(),
                updated_at: String::new(),
            },
            window,
            cx,
        )];
        cx.notify();
    }

    pub(super) fn workflow_run_blocks_editor(&self) -> bool {
        self.workflow_running
            || self.workflow_run.as_ref().is_some_and(|run| {
                matches!(
                    run.state(),
                    WorkflowRunState::Running | WorkflowRunState::AwaitingConfirmation
                )
            })
    }

    pub(super) fn workflow_binding_is_current(&self) -> bool {
        self.workflow_binding.as_ref().is_some_and(|binding| {
            self.session_id.as_ref() == Some(&binding.session_id)
                && self.ui_session_binding.as_ref() == Some(binding)
        })
    }

    pub(super) fn workflow_editor_locked(&self) -> bool {
        self.workflow_run_blocks_editor()
            || self.workflow_saving
            || self.workflow_loading
            || self.workflow_deleting
            || self.pending_workflow_transition.is_some()
            || self.confirm_workflow_delete
    }

    pub(super) fn request_workflow_transition(
        &mut self,
        transition: EditorTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_run_blocks_editor()
            || self.workflow_saving
            || self.workflow_loading
            || self.workflow_deleting
            || self.pending_workflow_transition.is_some()
            || self.confirm_workflow_delete
        {
            self.status = Some(super::command_message(
                "Finish or cancel the current workflow run or editor operation first",
            ));
            cx.notify();
            return;
        }
        if matches!(transition, EditorTransition::Delete) && self.selected_workflow.is_none() {
            self.status = Some(super::command_message("Select a saved workflow first"));
            cx.notify();
            return;
        }
        if matches!(transition, EditorTransition::Delete)
            && self
                .selected_workflow
                .as_ref()
                .is_some_and(|saved| saved.revision.is_none())
        {
            self.status = Some(super::command_message(
                "Workflow has no revision; unsafe deletion was blocked",
            ));
            cx.notify();
            return;
        }
        if self.workflow_draft_is_dirty(cx) {
            self.pending_workflow_transition = Some(transition);
            self.status = Some(super::command_message(
                "The workflow draft has unsaved changes. Save, discard, or cancel the switch",
            ));
            cx.notify();
            return;
        }
        self.apply_workflow_transition(transition, window, cx);
    }

    fn apply_workflow_transition(
        &mut self,
        transition: EditorTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match transition {
            EditorTransition::New => self.install_new_workflow(window, cx),
            EditorTransition::Open(id) => self.load_workflow(id, window, cx),
            EditorTransition::NewFromCommand(_)
            | EditorTransition::OpenKey(_)
            | EditorTransition::PreviewKey(_) => {
                self.status = Some(super::command_message(
                    "A snippet navigation request cannot be applied to a workflow",
                ));
                cx.notify();
            }
            EditorTransition::Delete => {
                self.confirm_workflow_delete = true;
                self.status = Some(super::command_message(
                    "The draft is saved or discarded. Confirm deletion of the workflow",
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn discard_workflow_transition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transition) = self.pending_workflow_transition.take() else {
            return;
        };
        if matches!(transition, EditorTransition::Delete)
            && let Some(saved) = self.selected_workflow.clone()
        {
            self.install_workflow(saved, window, cx);
        }
        self.apply_workflow_transition(transition, window, cx);
    }

    pub(super) fn cancel_workflow_transition(&mut self, cx: &mut Context<Self>) {
        self.pending_workflow_transition = None;
        self.pending_workflow_quick_run = None;
        self.status = None;
        cx.notify();
    }

    pub(super) fn quick_run_workflow(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_editor_locked() {
            self.status = Some(super::command_message(
                "Finish or cancel the current workflow run or editor operation first",
            ));
            cx.notify();
            return;
        }
        self.show_compact_detail(super::CommandsSection::Workflows, cx);
        if self
            .selected_workflow
            .as_ref()
            .is_some_and(|saved| saved.definition.id == id)
        {
            self.pending_workflow_quick_run = None;
            self.run_workflow(cx);
            return;
        }
        self.pending_workflow_quick_run = Some(id.clone());
        self.request_workflow_transition(EditorTransition::Open(id), window, cx);
    }

    fn load_workflow(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.workflow_editor_generation = self.workflow_editor_generation.wrapping_add(1).max(1);
        let generation = self.workflow_editor_generation;
        let service = self.commands.clone();
        let executor = self.executor.clone();
        self.workflow_loading = true;
        cx.spawn_in(window, async move |this, cx| {
            let loaded = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(super::command_error_context(
                            "Workflow loading was cancelled",
                        )));
                    }
                    service.get_workflow_versioned(id).await?.ok_or_else(|| {
                        AppError::not_found(super::command_error_context(
                            "Workflow definition no longer exists",
                        ))
                    })
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.workflow_editor_generation != generation {
                        return;
                    }
                    view.workflow_loading = false;
                    match loaded {
                        Ok(saved) => {
                            let loaded_id = saved.definition.id.clone();
                            let auto_run = view
                                .pending_workflow_quick_run
                                .take()
                                .is_some_and(|pending_id| pending_id == loaded_id);
                            view.install_workflow(saved, window, cx);
                            if auto_run {
                                view.run_workflow(cx);
                            }
                        }
                        Err(error) => {
                            view.pending_workflow_quick_run = None;
                            view.status = Some(crate::locale::static_text(error.public_message()).to_owned());
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn add_workflow_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow_editor_locked() || self.workflow_steps.len() >= 40 {
            return;
        }
        let sort_order = self.workflow_steps.len() as i64;
        let definition = CommandWorkflowStep {
            id: self.commands.new_definition_id(),
            title: super::command_message(format!("Step {}", sort_order + 1)),
            command: String::new(),
            description: None,
            scope: None,
            requires_confirmation: false,
            sort_order,
            created_at: String::new(),
            updated_at: String::new(),
        };
        self.workflow_steps
            .push(new_step_editor(definition, window, cx));
        cx.notify();
    }

    pub(super) fn remove_workflow_step(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.workflow_editor_locked()
            || self.workflow_steps.len() <= 1
            || index >= self.workflow_steps.len()
        {
            return;
        }
        self.workflow_steps.remove(index);
        refresh_step_order(&mut self.workflow_steps);
        cx.notify();
    }

    pub(super) fn move_workflow_step(
        &mut self,
        index: usize,
        offset: isize,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_editor_locked() || index >= self.workflow_steps.len() {
            return;
        }
        let destination = index as isize + offset;
        if !(0..self.workflow_steps.len() as isize).contains(&destination) {
            return;
        }
        self.workflow_steps.swap(index, destination as usize);
        refresh_step_order(&mut self.workflow_steps);
        cx.notify();
    }

    pub(super) fn set_workflow_step_confirmation(
        &mut self,
        index: usize,
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_editor_locked() {
            return;
        }
        let Some(step) = self.workflow_steps.get_mut(index) else {
            return;
        };
        if step.definition.requires_confirmation != checked {
            step.definition.requires_confirmation = checked;
            cx.notify();
        }
    }

    pub(super) fn open_workflow(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_workflow_quick_run = None;
        self.show_compact_detail(super::CommandsSection::Workflows, cx);
        if self
            .selected_workflow
            .as_ref()
            .is_some_and(|saved| saved.definition.id == id)
        {
            return;
        }
        self.request_workflow_transition(EditorTransition::Open(id), window, cx);
    }

    pub(super) fn collect_workflow_steps(
        &self,
        cx: &mut Context<Self>,
    ) -> Result<Vec<CommandWorkflowStep>, String> {
        if self.workflow_steps.is_empty() {
            return Err(super::command_message(
                "A workflow must have at least one step",
            ));
        }
        if self.workflow_steps.len() > 40 {
            return Err(super::command_message(
                "A workflow can have at most 40 steps",
            ));
        }
        self.workflow_steps
            .iter()
            .enumerate()
            .map(|(index, editor)| {
                let title = editor
                    .title
                    .update(cx, |input, _| input.value().to_string());
                let command = editor
                    .command
                    .update(cx, |input, _| input.text().to_string());
                let title = title.trim();
                if title.is_empty() || title.chars().count() > 80 {
                    return Err(super::command_message(
                        "Step titles must contain 1 to 80 characters",
                    ));
                }
                if command.trim().is_empty() {
                    return Err(super::command_message("Step script cannot be empty"));
                }
                if command.chars().count() > 8_000 || command.len() > 32_000 {
                    return Err(super::command_message(
                        "Each script is limited to 8,000 characters and 32,000 UTF-8 bytes",
                    ));
                }
                if command
                    .chars()
                    .any(|character| matches!(character, '\r' | '\0' | '\u{1b}'))
                {
                    return Err(super::command_message(
                        "Scripts cannot contain CR, NUL, or ESC control characters",
                    ));
                }
                let mut definition = editor.definition.clone();
                definition.title = title.to_owned();
                definition.command = command;
                definition.sort_order = index as i64;
                Ok(definition)
            })
            .collect()
    }

    pub(super) fn workflow_draft_matches_saved(&self, cx: &mut Context<Self>) -> bool {
        let Some(saved) = self.selected_workflow.as_ref() else {
            return false;
        };
        let title = self
            .workflow_title
            .update(cx, |input, _| input.value().to_string());
        if title.trim() != saved.definition.title.as_str() {
            return false;
        }
        let Ok(steps) = self.collect_workflow_steps(cx) else {
            return false;
        };
        steps.len() == saved.definition.steps.len()
            && steps
                .iter()
                .zip(&saved.definition.steps)
                .all(|(draft, stored)| same_workflow_step_content(draft, stored))
    }

    pub(super) fn workflow_draft_is_dirty(&self, cx: &mut Context<Self>) -> bool {
        if self.selected_workflow.is_some() {
            return !self.workflow_draft_matches_saved(cx);
        }
        if !self.workflow_is_new {
            return false;
        }
        let title_is_set = self
            .workflow_title
            .update(cx, |input, _| !input.value().trim().is_empty());
        if title_is_set || self.workflow_steps.len() != 1 {
            return true;
        }
        let step = &self.workflow_steps[0];
        let title = step.title.update(cx, |input, _| input.value().to_string());
        let command = step.command.update(cx, |input, _| input.text().to_string());
        (title != "Step 1" && title != super::command_message("Step 1"))
            || !command.is_empty()
            || step.definition.requires_confirmation
    }

    pub(super) fn request_workflow_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_workflow_transition(EditorTransition::Delete, window, cx);
    }

    pub(super) fn confirm_delete_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_workflow_delete
            || self.workflow_run_blocks_editor()
            || self.workflow_saving
            || self.workflow_loading
            || self.workflow_deleting
            || self.pending_workflow_transition.is_some()
        {
            return;
        }
        let Some(saved) = self.selected_workflow.clone() else {
            self.confirm_workflow_delete = false;
            self.status = Some(super::command_message("Select a saved workflow first"));
            cx.notify();
            return;
        };
        let Some(revision) = saved.revision else {
            self.confirm_workflow_delete = false;
            self.status = Some(super::command_message(
                "Workflow has no revision; unsafe deletion was blocked",
            ));
            cx.notify();
            return;
        };

        self.workflow_delete_generation = self.workflow_delete_generation.wrapping_add(1).max(1);
        let delete_generation = self.workflow_delete_generation;
        self.workflow_editor_generation = self.workflow_editor_generation.wrapping_add(1).max(1);
        let editor_generation = self.workflow_editor_generation;
        self.confirm_workflow_delete = false;
        self.workflow_deleting = true;
        self.status = Some(super::command_message(
            "Deleting workflow with its current revision…",
        ));
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let id = saved.definition.id;
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(super::command_error_context(
                            "Workflow deletion was cancelled",
                        )));
                    }
                    service.delete_workflow_versioned(id, revision).await
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.workflow_editor_generation != editor_generation
                        || view.workflow_delete_generation != delete_generation
                    {
                        return;
                    }
                    view.workflow_deleting = false;
                    match result {
                        Ok(true) => {
                            view.install_new_workflow(window, cx);
                            if view.compact_layout {
                                view.compact_detail = None;
                            }
                            view.status = None;
                            view.reload_panel(PanelReload::Catalogs, cx);
                        }
                        Ok(false) => {
                            view.status = Some(super::command_message(
                                "Workflow no longer exists; the draft and revision were retained",
                            ));
                            cx.notify();
                        }
                        Err(error) => {
                            view.status = Some(crate::locale::static_text(error.public_message()).to_owned());
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn cancel_workflow_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_workflow_delete = false;
        self.status = None;
        cx.notify();
    }

    pub(super) fn save_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow_run_blocks_editor()
            || self.workflow_saving
            || self.workflow_loading
            || self.workflow_deleting
            || self.confirm_workflow_delete
        {
            self.status = Some(super::command_message(
                "Workflow definitions cannot be saved while a run is active",
            ));
            cx.notify();
            return;
        }
        let title = self
            .workflow_title
            .update(cx, |input, _| input.value().to_string());
        if title.trim().is_empty() || title.chars().count() > 80 {
            self.pending_workflow_transition = None;
            self.status = Some(super::command_message(
                "Workflow names must contain 1 to 80 characters",
            ));
            cx.notify();
            return;
        }
        let steps = match self.collect_workflow_steps(cx) {
            Ok(steps) => steps,
            Err(message) => {
                self.pending_workflow_transition = None;
                self.status = Some(message);
                cx.notify();
                return;
            }
        };
        let workflow = self
            .selected_workflow
            .as_ref()
            .map(|saved| saved.definition.clone());
        let (definition, revision) = match workflow {
            Some(mut workflow) => {
                workflow.title = title.trim().to_owned();
                workflow.steps = steps;
                (
                    workflow,
                    self.selected_workflow
                        .as_ref()
                        .and_then(|saved| saved.revision.clone()),
                )
            }
            None => (
                CommandWorkflow {
                    id: self.commands.new_definition_id(),
                    title: title.trim().to_owned(),
                    description: None,
                    tags: Vec::new(),
                    scope: WorkflowScope::Any,
                    steps,
                    sort_order: 0,
                    created_at: String::new(),
                    updated_at: String::new(),
                },
                None,
            ),
        };
        let service = self.commands.clone();
        let executor = self.executor.clone();
        self.workflow_editor_generation = self.workflow_editor_generation.wrapping_add(1).max(1);
        let generation = self.workflow_editor_generation;
        self.workflow_saving = true;
        self.status = Some(super::command_message("Saving workflow…"));
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let saved = service
                        .save_workflow_versioned(definition, revision)
                        .await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(super::command_error_context(
                            "Workflow save was cancelled",
                        )));
                    }
                    Ok(saved)
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_workflow_save(generation, result, window, cx)
                });
            });
        })
        .detach();
    }

    fn finish_workflow_save(
        &mut self,
        generation: u64,
        result: Result<VersionedCommandDefinition<CommandWorkflow>, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if generation != self.workflow_editor_generation {
            return;
        }
        self.workflow_saving = false;
        match result {
            Ok(saved) => {
                let transition = self.pending_workflow_transition.take();
                self.install_workflow(saved, window, cx);
                self.workflow_is_new = false;
                self.reload_panel(PanelReload::Catalogs, cx);
                if let Some(transition) = transition {
                    self.apply_workflow_transition(transition, window, cx);
                } else {
                    self.status = None;
                }
            }
            Err(error) => {
                self.pending_workflow_transition = None;
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned());
            }
        }
        cx.notify();
    }

    pub(super) fn install_workflow(
        &mut self,
        saved: VersionedCommandDefinition<CommandWorkflow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_run_blocks_editor() {
            return;
        }
        self.workflow_editor_generation = self.workflow_editor_generation.wrapping_add(1).max(1);
        self.workflow_saving = false;
        self.workflow_loading = false;
        self.workflow_deleting = false;
        if let Some(control) = self.workflow_control.take() {
            control.cancel();
        }
        self.workflow_generation = self.workflow_generation.wrapping_add(1);
        self.workflow_run = None;
        self.workflow_progress = None;
        self.workflow_binding = None;
        self.workflow_session_info = None;
        self.workflow_attempts.clear();
        self.workflow_running = false;
        self.workflow_title.update(cx, |input, cx| {
            input.set_value(saved.definition.title.clone(), window, cx)
        });
        self.workflow_steps = saved
            .definition
            .steps
            .iter()
            .cloned()
            .map(|step| new_step_editor(step, window, cx))
            .collect();
        self.selected_workflow = Some(saved);
        self.workflow_is_new = false;
        self.pending_workflow_transition = None;
        self.pending_workflow_quick_run = None;
        self.confirm_workflow_delete = false;
        self.configuration_conflict = None;
        self.status = None;
        cx.notify();
    }
}

fn new_step_editor(
    definition: CommandWorkflowStep,
    window: &mut Window,
    cx: &mut Context<CommandsView>,
) -> WorkflowStepEditor {
    let title_value = definition.title.clone();
    let command_value = definition.command.clone();
    WorkflowStepEditor {
        definition,
        title: cx.new(|cx| InputState::new(window, cx).default_value(title_value)),
        command: cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text(
                    "Full shell script; preserves newlines, quotes, and heredocs",
                ))
                .default_value(command_value)
                .auto_grow(4, 16)
        }),
    }
}

fn refresh_step_order(steps: &mut [WorkflowStepEditor]) {
    for (index, step) in steps.iter_mut().enumerate() {
        step.definition.sort_order = index as i64;
    }
}

fn same_workflow_step_content(left: &CommandWorkflowStep, right: &CommandWorkflowStep) -> bool {
    left.id == right.id
        && left.title == right.title
        && left.command == right.command
        && left.description == right.description
        && left.scope == right.scope
        && left.requires_confirmation == right.requires_confirmation
}
