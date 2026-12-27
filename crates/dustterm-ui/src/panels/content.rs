//! Creates and owns the pages and tabs in the centre.

use std::{collections::BTreeMap, future::Future, pin::Pin, sync::Arc, time::Instant};

use gpui_kit::{AnyView, App, Window};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::identity::TabId;
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentInstanceIdentity {
    scope: TabId,
    generation: u64,
}

impl ContentInstanceIdentity {
    pub fn scope(&self) -> &TabId {
        &self.scope
    }
}

#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.content.stateChanged", no_json, no_register)]
pub struct ContentStateChanged {
    pub identity: ContentInstanceIdentity,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContentSavedState {
    pub version: u32,
    pub value: Value,
}

pub type ContentCloseFuture = Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'static>>;

pub trait ContentFactory: Send + Sync + 'static {
    fn content_id(&self) -> &str;

    fn supports_state_version(&self, version: u32) -> bool {
        version == 1
    }

    fn create(
        &self,
        scope: &TabId,
        state: Option<&ContentSavedState>,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<Box<dyn ContentInstance>>;

    fn create_with_identity(
        &self,
        identity: &ContentInstanceIdentity,
        state: Option<&ContentSavedState>,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<Box<dyn ContentInstance>> {
        self.create(identity.scope(), state, window, cx)
    }
}

pub trait ContentInstance {
    fn view(&self) -> AnyView;

    fn snapshot(&self, cx: &App) -> AppResult<ContentSavedState>;

    fn activate(&mut self, _window: &mut Window, _cx: &mut App) -> AppResult<()> {
        Ok(())
    }

    fn visibility_changed(
        &mut self,
        _visible: bool,
        _window_active: bool,
        _cx: &mut App,
    ) -> AppResult<()> {
        Ok(())
    }

    fn focus(&mut self, _window: &mut Window, _cx: &mut App) -> AppResult<()> {
        Ok(())
    }

    fn begin_close(&mut self, deadline: Instant, cx: &mut App) -> AppResult<ContentCloseFuture>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentCloseToken {
    scope: TabId,
    generation: u64,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentPhase {
    Open,
    Closing,
    CloseFailed,
    Closed,
}

struct HostedContent {
    content_id: String,
    identity: ContentInstanceIdentity,
    instance: Box<dyn ContentInstance>,
    phase: ContentPhase,
    closing_generation: Option<u64>,
    visibility: Option<(bool, bool)>,
}

#[derive(Default)]
pub struct ContentHost {
    factories: BTreeMap<String, Arc<dyn ContentFactory>>,
    instances: BTreeMap<TabId, HostedContent>,
    next_generation: u64,
    next_instance_generation: u64,
}

impl ContentHost {
    pub fn register(&mut self, factory: Arc<dyn ContentFactory>) -> AppResult<()> {
        let content_id = factory.content_id();
        if content_id.trim().is_empty() || content_id.chars().any(char::is_control) {
            return Err(AppError::invalid("The content contribution identity is invalid"));
        }
        if self.factories.contains_key(content_id) {
            return Err(AppError::conflict("The content contribution identity is duplicated"));
        }
        self.factories.insert(content_id.to_owned(), factory);
        Ok(())
    }

    pub fn is_registered(&self, content_id: &str) -> bool {
        self.factories.contains_key(content_id)
    }

    pub fn open(
        &mut self,
        scope: TabId,
        content_id: &str,
        state: Option<&ContentSavedState>,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<()> {
        if self.instances.contains_key(&scope) {
            return Err(AppError::conflict("The content instance already exists"));
        }
        let factory = self
            .factories
            .get(content_id)
            .ok_or_else(|| AppError::not_found("The content contribution is unavailable"))?;
        if state.is_some_and(|saved| !factory.supports_state_version(saved.version)) {
            return Err(AppError::unsupported("This content state version is not supported"));
        }
        let generation = self
            .next_instance_generation
            .checked_add(1)
            .ok_or_else(|| AppError::conflict("The content instance generation is exhausted"))?;
        self.next_instance_generation = generation;
        let identity = ContentInstanceIdentity {
            scope: scope.clone(),
            generation,
        };
        let instance = factory.create_with_identity(&identity, state, window, cx)?;
        self.instances.insert(
            scope,
            HostedContent {
                content_id: content_id.to_owned(),
                identity,
                instance,
                phase: ContentPhase::Open,
                closing_generation: None,
                visibility: None,
            },
        );
        Ok(())
    }

    pub fn view(&self, scope: &TabId) -> Option<AnyView> {
        self.instances
            .get(scope)
            .filter(|entry| entry.phase != ContentPhase::Closed)
            .map(|entry| entry.instance.view())
    }

    pub fn view_for_mount(&self, scope: &TabId, window_active: bool) -> Option<AnyView> {
        self.instances
            .get(scope)
            .filter(|entry| {
                entry.phase != ContentPhase::Closed
                    && entry.visibility == Some((true, window_active))
            })
            .map(|entry| entry.instance.view())
    }

    pub fn content_id(&self, scope: &TabId) -> Option<&str> {
        self.instances
            .get(scope)
            .map(|entry| entry.content_id.as_str())
    }

    pub fn matches_identity(&self, identity: &ContentInstanceIdentity) -> bool {
        self.instances.get(identity.scope()).is_some_and(|entry| {
            entry.identity == *identity
                && matches!(entry.phase, ContentPhase::Open | ContentPhase::CloseFailed)
        })
    }

    pub fn scopes(&self) -> Vec<TabId> {
        self.instances.keys().cloned().collect()
    }

    pub fn phase(&self, scope: &TabId) -> Option<ContentPhase> {
        self.instances.get(scope).map(|entry| entry.phase)
    }

    pub fn activate(
        &mut self,
        scope: &TabId,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<()> {
        let entry = self
            .instances
            .get_mut(scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if matches!(entry.phase, ContentPhase::Closing | ContentPhase::Closed) {
            return Err(AppError::conflict("The content instance is closing or closed"));
        }
        entry.instance.activate(window, cx)
    }

    pub fn visibility_changed(
        &mut self,
        scope: &TabId,
        visible: bool,
        window_active: bool,
        cx: &mut App,
    ) -> AppResult<()> {
        let entry = self
            .instances
            .get_mut(scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if matches!(entry.phase, ContentPhase::Closing | ContentPhase::Closed) {
            return Ok(());
        }
        if entry.visibility == Some((visible, window_active)) {
            return Ok(());
        }
        entry
            .instance
            .visibility_changed(visible, window_active, cx)?;
        entry.visibility = Some((visible, window_active));
        Ok(())
    }

    pub fn focus(
        &mut self,
        scope: &TabId,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<()> {
        let entry = self
            .instances
            .get_mut(scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if matches!(entry.phase, ContentPhase::Closing | ContentPhase::Closed) {
            return Err(AppError::conflict("The content instance is closing or closed"));
        }
        entry.instance.focus(window, cx)
    }

    pub fn snapshot(&self, scope: &TabId, cx: &App) -> AppResult<ContentSavedState> {
        let entry = self
            .instances
            .get(scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if matches!(entry.phase, ContentPhase::Closing | ContentPhase::Closed) {
            return Err(AppError::conflict("The content instance is closing or closed"));
        }
        let state = entry.instance.snapshot(cx)?;
        let factory = self
            .factories
            .get(&entry.content_id)
            .ok_or_else(|| AppError::not_found("The content contribution is unavailable"))?;
        if !factory.supports_state_version(state.version) {
            return Err(AppError::unsupported("This content state version is not supported"));
        }
        Ok(state)
    }

    pub fn begin_close(
        &mut self,
        scope: &TabId,
        deadline: Instant,
        cx: &mut App,
    ) -> AppResult<(ContentCloseToken, ContentCloseFuture)> {
        let entry = self
            .instances
            .get_mut(scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if matches!(entry.phase, ContentPhase::Closing | ContentPhase::Closed) {
            return Err(AppError::conflict("The content instance is closing or closed"));
        }
        if deadline <= Instant::now() {
            return Err(AppError::Timeout {
                operation: "Close content instance",
            });
        }
        let generation = self
            .next_generation
            .checked_add(1)
            .ok_or_else(|| AppError::conflict("The content close generation is exhausted"))?;
        let future = match entry.instance.begin_close(deadline, cx) {
            Ok(future) => future,
            Err(error) => {
                entry.phase = ContentPhase::CloseFailed;
                return Err(error);
            }
        };
        self.next_generation = generation;
        entry.phase = ContentPhase::Closing;
        entry.closing_generation = Some(generation);
        Ok((
            ContentCloseToken {
                scope: scope.clone(),
                generation,
                deadline,
            },
            future,
        ))
    }

    pub fn complete_close(
        &mut self,
        token: ContentCloseToken,
        result: AppResult<()>,
    ) -> AppResult<()> {
        let entry = self
            .instances
            .get_mut(&token.scope)
            .ok_or_else(|| AppError::not_found("The content instance does not exist"))?;
        if entry.phase != ContentPhase::Closing
            || entry.closing_generation != Some(token.generation)
        {
            return Err(AppError::conflict("The content close receipt expired"));
        }
        entry.closing_generation = None;
        if result.is_ok() && Instant::now() > token.deadline {
            entry.phase = ContentPhase::CloseFailed;
            return Err(AppError::Timeout {
                operation: "Close content instance",
            });
        }
        match result {
            Ok(()) => {
                entry.phase = ContentPhase::Closed;
                Ok(())
            }
            Err(error) => {
                entry.phase = ContentPhase::CloseFailed;
                Err(error)
            }
        }
    }

    pub fn finalize_close(&mut self, scope: &TabId) -> AppResult<()> {
        match self.phase(scope) {
            Some(ContentPhase::Closed) => {
                self.instances.remove(scope);
                Ok(())
            }
            Some(_) => Err(AppError::conflict("The content instance has not finished closing")),
            None => Err(AppError::not_found("The content instance does not exist")),
        }
    }
}
