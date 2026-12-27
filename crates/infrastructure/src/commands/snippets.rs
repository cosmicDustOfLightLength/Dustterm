//! File format v1 of `snippets/*.toml`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{MAX_SNIPPET_TRANSFER_ITEMS, SnippetRepository, VersionedCommandDefinition},
};
use dustterm_domain::commands::{
    SnippetCatalogItem, SnippetCatalogListRequest, SnippetCatalogOrigin, SnippetContextBinding,
    SnippetContextBindingKind, SnippetDefaultAction, SnippetDefinition, SnippetRisk, SnippetScope,
    SnippetVariable, SnippetVariableKind, SnippetVariableRenderStrategy,
};
use dustterm_domain::preferences::ConfigRevision;
use serde::{Deserialize, Serialize};

use super::{
    builtin_snippets::builtin_snippet_catalog,
    catalog::{FileCommandCatalogRepository, document_id},
};

const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct SnippetTomlDocument {
    schema_version: u32,
    id: String,
    title: String,
    command: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    scope: SnippetScope,
    #[serde(default)]
    sort_order: i64,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    risk: Option<SnippetRisk>,
    #[serde(default)]
    default_action: Option<SnippetDefaultAction>,
    #[serde(default)]
    variables: Vec<SnippetVariableTomlEntry>,
    #[serde(default)]
    context_bindings: Vec<SnippetContextBindingTomlEntry>,
    #[serde(default)]
    derived_from: Option<String>,
    #[serde(flatten)]
    extra_fields: BTreeMap<String, toml::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
struct SnippetVariableTomlEntry {
    name: String,
    label: String,
    #[serde(default)]
    description: String,
    kind: SnippetVariableKind,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default_value: Option<String>,
    #[serde(default)]
    suggestions: Vec<String>,
    #[serde(default)]
    validation: Option<String>,
    render_strategy: SnippetVariableRenderStrategy,
    #[serde(default)]
    sensitive: bool,
    #[serde(flatten)]
    extra_fields: BTreeMap<String, toml::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
struct SnippetContextBindingTomlEntry {
    kind: SnippetContextBindingKind,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(flatten)]
    extra_fields: BTreeMap<String, toml::Value>,
}

impl SnippetVariableTomlEntry {
    fn from_domain(variable: SnippetVariable, previous: Option<&Self>) -> Self {
        Self {
            name: variable.name,
            label: variable.label,
            description: variable.description,
            kind: variable.kind,
            required: variable.required,
            default_value: variable.default_value,
            suggestions: variable.suggestions,
            validation: variable.validation,
            render_strategy: variable.render_strategy,
            sensitive: variable.sensitive,
            extra_fields: previous.map_or_else(BTreeMap::new, |old| old.extra_fields.clone()),
        }
    }

    fn into_domain(self) -> SnippetVariable {
        SnippetVariable {
            name: self.name,
            label: self.label,
            description: self.description,
            kind: self.kind,
            required: self.required,
            default_value: self.default_value,
            suggestions: self.suggestions,
            validation: self.validation,
            render_strategy: self.render_strategy,
            sensitive: self.sensitive,
        }
    }
}

impl SnippetContextBindingTomlEntry {
    fn from_domain(binding: SnippetContextBinding, previous: Option<&Self>) -> Self {
        Self {
            kind: binding.kind,
            target_id: binding.target_id,
            extra_fields: previous.map_or_else(BTreeMap::new, |old| old.extra_fields.clone()),
        }
    }

    fn into_domain(self) -> SnippetContextBinding {
        SnippetContextBinding {
            kind: self.kind,
            target_id: self.target_id,
        }
    }
}

impl FileCommandCatalogRepository {
    fn list_snippets(
        &self,
        request: SnippetCatalogListRequest,
    ) -> AppResult<Vec<SnippetCatalogItem>> {
        let mut items = if request.origin == Some(SnippetCatalogOrigin::User) {
            Vec::new()
        } else {
            builtin_snippet_catalog()?
        };
        if request.origin != Some(SnippetCatalogOrigin::Builtin) {
            let _lock = self.lock()?;
            self.ensure_import_journal_resolved()?;
            let paths = self.list_paths("snippets")?;
            items.reserve(paths.len());
            for path in &paths {
                if let Some((definition, document, _)) = self.read_snippet(path)? {
                    items.push(to_catalog_item(definition, document));
                }
            }
        }
        let query = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .map(str::to_lowercase);
        items.retain(|item| snippet_matches(item, &request, query.as_deref()));
        items.sort_by(|left, right| {
            pack_rank(&left.pack)
                .cmp(&pack_rank(&right.pack))
                .then_with(|| left.pack.cmp(&right.pack))
                .then_with(|| left.category.cmp(&right.category))
                .then_with(|| left.sort_order.cmp(&right.sort_order))
                .then_with(|| left.id.cmp(&right.id))
        });
        if let Some(limit) = request.limit {
            items.truncate(limit.clamp(1, MAX_SNIPPET_TRANSFER_ITEMS));
        }
        Ok(items)
    }

    fn get_catalog_item_sync(
        &self,
        origin: SnippetCatalogOrigin,
        snippet_id: &str,
    ) -> AppResult<Option<SnippetCatalogItem>> {
        match origin {
            SnippetCatalogOrigin::Builtin => Ok(builtin_snippet_catalog()?
                .into_iter()
                .find(|item| item.id == snippet_id)),
            SnippetCatalogOrigin::User => {
                let _lock = self.lock()?;
                self.ensure_import_journal_resolved()?;
                let path = self.document_path("snippets", snippet_id)?;
                Ok(self
                    .read_snippet(&path)?
                    .map(|(definition, document, _)| to_catalog_item(definition, document)))
            }
        }
    }

    fn get_snippet(
        &self,
        id: &str,
    ) -> AppResult<
        Option<(
            SnippetDefinition,
            dustterm_domain::preferences::ConfigRevision,
        )>,
    > {
        let _lock = self.lock()?;
        self.ensure_import_journal_resolved()?;
        let path = self.document_path("snippets", id)?;
        self.read_snippet(&path)
            .map(|value| value.map(|(definition, _, revision)| (definition, revision)))
    }

    pub(super) fn read_snippet(
        &self,
        path: &std::path::Path,
    ) -> AppResult<
        Option<(
            SnippetDefinition,
            SnippetTomlDocument,
            dustterm_domain::preferences::ConfigRevision,
        )>,
    > {
        let Some((source, revision)) = self.read_document(path)? else {
            return Ok(None);
        };
        let document: SnippetTomlDocument = toml::from_str(&source).map_err(|source| {
            AppError::infrastructure_with_source("The snippet file format is invalid", source)
        })?;
        if document.schema_version != SCHEMA_VERSION || document.id != document_id(path)? {
            return Err(AppError::conflict(
                "The snippet version or file identifier does not match; the original file was kept",
            ));
        }
        let definition = to_definition(&document);
        definition
            .validate()
            .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
        Ok(Some((definition, document, revision)))
    }

    fn create_snippet(&self, definition: SnippetDefinition) -> AppResult<SnippetDefinition> {
        definition
            .validate()
            .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
        let _lock = self.lock()?;
        self.ensure_import_journal_resolved()?;
        let path = self.document_path("snippets", &definition.id)?;
        if self.read_document(&path)?.is_some() {
            return Err(AppError::conflict(
                "The snippet already exists; read its revision before updating",
            ));
        }
        let document = SnippetTomlDocument::new(definition.clone(), None);
        let source = serialize_snippet_document(None, &document)?;
        self.write_document(&path, &source, None)?;
        Ok(definition)
    }

    fn save_snippet_versioned(
        &self,
        definition: SnippetDefinition,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        self.ensure_writable()?;
        definition
            .validate()
            .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
        let _lock = self.lock()?;
        self.ensure_import_journal_resolved()?;
        let path = self.document_path("snippets", &definition.id)?;
        let previous = self.read_snippet(&path)?;
        match (&expected_revision, previous.as_ref()) {
            (None, None) => {}
            (Some(expected), Some((_, _, actual))) if expected == actual => {}
            _ => {
                return Err(AppError::conflict(
                    "The snippet was changed by another action; reload it before saving",
                ));
            }
        }
        let previous_source = match (previous.as_ref(), self.read_document(&path)?) {
            (None, None) => None,
            (Some((_, _, expected_revision)), Some((source, actual_revision)))
                if expected_revision == &actual_revision =>
            {
                Some(source)
            }
            _ => {
                return Err(AppError::conflict(
                    "The snippet was changed while saving was being prepared; reload it before saving",
                ));
            }
        };
        let document = SnippetTomlDocument::new(
            definition.clone(),
            previous.as_ref().map(|(_, document, _)| document),
        );
        let source = serialize_snippet_document(previous_source.as_deref(), &document)?;
        let revision = self.write_document(&path, &source, expected_revision.as_ref())?;
        Ok(VersionedCommandDefinition {
            definition,
            revision: Some(revision),
        })
    }

    fn remove_snippet(&self, id: &str) -> AppResult<bool> {
        self.ensure_writable()?;
        let _lock = self.lock()?;
        self.ensure_import_journal_resolved()?;
        let path = self.document_path("snippets", id)?;
        let revision = self.read_snippet(&path)?.map(|(_, _, revision)| revision);
        self.delete_document(&path, revision.as_ref())
    }

    fn remove_snippet_versioned(
        &self,
        id: &str,
        expected_revision: &ConfigRevision,
    ) -> AppResult<bool> {
        self.ensure_writable()?;
        let _lock = self.lock()?;
        self.ensure_import_journal_resolved()?;
        let path = self.document_path("snippets", id)?;
        let Some((_, _, current_revision)) = self.read_snippet(&path)? else {
            return Ok(false);
        };
        if &current_revision != expected_revision {
            return Err(AppError::conflict(
                "The snippet was changed by another action; reload it before deleting",
            ));
        }
        self.delete_document(&path, Some(expected_revision))
    }
}

#[async_trait]
impl SnippetRepository for FileCommandCatalogRepository {
    async fn list(&self, request: SnippetCatalogListRequest) -> AppResult<Vec<SnippetCatalogItem>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.list_snippets(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet list task ended unexpectedly", source)
            })?
    }

    async fn get_catalog_item(
        &self,
        origin: SnippetCatalogOrigin,
        snippet_id: String,
    ) -> AppResult<Option<SnippetCatalogItem>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.get_catalog_item_sync(origin, &snippet_id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The exact snippet catalog query task ended unexpectedly", source)
            })?
    }

    async fn catalog_identity_exists(
        &self,
        origin: SnippetCatalogOrigin,
        snippet_id: String,
    ) -> AppResult<bool> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || match origin {
            SnippetCatalogOrigin::Builtin => Ok(builtin_snippet_catalog()?
                .iter()
                .any(|item| item.id == snippet_id)),
            SnippetCatalogOrigin::User => repository
                .get_snippet(&snippet_id)
                .map(|snippet| snippet.is_some()),
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet catalog identity query task ended unexpectedly", source)
        })?
    }

    async fn commit_import_batch(
        &self,
        request: dustterm_application::commands::SnippetImportBatchRequest,
    ) -> AppResult<dustterm_application::commands::SnippetImportBatchState> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.commit_import_batch_sync(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet import transaction task ended unexpectedly", source)
            })?
    }

    async fn import_batch_status(
        &self,
        batch_id: String,
    ) -> AppResult<dustterm_application::commands::SnippetImportBatchState> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.import_batch_status_sync(batch_id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet import state query task ended unexpectedly", source)
            })?
    }

    async fn get_user(&self, snippet_id: String) -> AppResult<Option<SnippetDefinition>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository
                .get_snippet(&snippet_id)
                .map(|item| item.map(|(definition, _)| definition))
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet read task ended unexpectedly", source)
        })?
    }

    async fn save_user(&self, definition: SnippetDefinition) -> AppResult<SnippetDefinition> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.create_snippet(definition))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet save task ended unexpectedly", source)
            })?
    }

    async fn delete_user(&self, snippet_id: String) -> AppResult<bool> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.remove_snippet(&snippet_id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet delete task ended unexpectedly", source)
            })?
    }

    async fn get_user_versioned(
        &self,
        snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.get_snippet(&snippet_id).map(|item| {
                item.map(|(definition, revision)| VersionedCommandDefinition {
                    definition,
                    revision: Some(revision),
                })
            })
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet read task ended unexpectedly", source)
        })?
    }

    async fn save_user_versioned(
        &self,
        definition: SnippetDefinition,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.save_snippet_versioned(definition, expected_revision)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet save task ended unexpectedly", source)
        })?
    }

    async fn delete_user_versioned(
        &self,
        snippet_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.remove_snippet_versioned(&snippet_id, &expected_revision)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet delete task ended unexpectedly", source)
        })?
    }
}

impl SnippetTomlDocument {
    pub(super) fn sort_order(&self) -> i64 {
        self.sort_order
    }

    fn new(definition: SnippetDefinition, previous: Option<&Self>) -> Self {
        let now = now_unix_millis();
        let variables = definition
            .variables
            .into_iter()
            .map(|variable| {
                let prior = previous.and_then(|document| {
                    document
                        .variables
                        .iter()
                        .find(|entry| entry.name == variable.name)
                });
                SnippetVariableTomlEntry::from_domain(variable, prior)
            })
            .collect();
        let context_bindings = definition
            .context_bindings
            .into_iter()
            .map(|binding| {
                let prior = previous.and_then(|document| {
                    document.context_bindings.iter().find(|entry| {
                        entry.kind == binding.kind && entry.target_id == binding.target_id
                    })
                });
                SnippetContextBindingTomlEntry::from_domain(binding, prior)
            })
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            id: definition.id,
            title: definition.title,
            command: definition.command,
            description: definition.description,
            tags: definition.tags,
            scope: definition.scope,
            sort_order: definition.sort_order,
            created_at: previous
                .map_or_else(|| now.clone(), |document| document.created_at.clone()),
            updated_at: now,
            category: definition.category,
            risk: Some(definition.risk),
            default_action: Some(definition.default_action),
            variables,
            context_bindings,
            derived_from: definition.derived_from,
            extra_fields: previous
                .map_or_else(BTreeMap::new, |document| document.extra_fields.clone()),
        }
    }
}

pub(super) fn serialize_new_snippet(definition: SnippetDefinition) -> AppResult<String> {
    let document = SnippetTomlDocument::new(definition, None);
    serialize_snippet_document(None, &document)
}

fn serialize_snippet_document(
    previous_source: Option<&str>,
    replacement: &SnippetTomlDocument,
) -> AppResult<String> {
    let mut document = match previous_source {
        Some(source) => source.parse::<toml_edit::DocumentMut>().map_err(|source| {
            AppError::infrastructure_with_source("The snippet TOML cannot be patched safely", source)
        })?,
        None => toml_edit::DocumentMut::new(),
    };
    let projected = toml_edit::ser::to_document(replacement)
        .map_err(|source| AppError::infrastructure_with_source("Serializing the snippet failed", source))?;

    for key in [
        "schema_version",
        "id",
        "title",
        "command",
        "description",
        "tags",
        "scope",
        "sort_order",
        "created_at",
        "updated_at",
        "category",
        "risk",
        "default_action",
        "derived_from",
    ] {
        replace_item_preserving_decor(&mut document, key, projected.get(key));
    }
    patch_snippet_array_of_tables(
        &mut document,
        &projected,
        "variables",
        &[
            "name",
            "label",
            "description",
            "kind",
            "required",
            "default_value",
            "suggestions",
            "validation",
            "render_strategy",
            "sensitive",
        ],
        false,
    )?;
    patch_snippet_array_of_tables(
        &mut document,
        &projected,
        "context_bindings",
        &["kind", "target_id"],
        true,
    )?;

    let source = document.to_string();
    let readback: SnippetTomlDocument = toml::from_str(&source).map_err(|source| {
        AppError::infrastructure_with_source("The serialized snippet cannot be read back", source)
    })?;
    if readback.schema_version != SCHEMA_VERSION
        || readback.schema_version != replacement.schema_version
        || readback.id != replacement.id
        || readback.created_at != replacement.created_at
        || readback.updated_at != replacement.updated_at
        || to_definition(&readback) != to_definition(replacement)
    {
        return Err(AppError::infrastructure(
            "The serialized snippet does not match the definition to write",
        ));
    }
    Ok(source)
}

fn patch_snippet_array_of_tables(
    document: &mut toml_edit::DocumentMut,
    projected: &toml_edit::DocumentMut,
    key: &str,
    owned_fields: &[&str],
    binding_identity: bool,
) -> AppResult<()> {
    let Some(projected_item) = projected.get(key) else {
        document.remove(key);
        return Ok(());
    };

    let new_tables = match projected_item {
        toml_edit::Item::ArrayOfTables(tables) => tables.iter().cloned().collect::<Vec<_>>(),
        toml_edit::Item::Value(value) => {
            let array = value
                .as_array()
                .ok_or_else(|| AppError::infrastructure("The serialized form of the snippet array is invalid"))?;
            array
                .iter()
                .map(|value| {
                    value
                        .as_inline_table()
                        .map(|table| table.clone().into_table())
                        .ok_or_else(|| AppError::infrastructure("The snippet array contains an item that is not a table"))
                })
                .collect::<AppResult<Vec<_>>>()?
        }
        _ => return Err(AppError::infrastructure("The serialized form of the snippet array is invalid")),
    };
    if new_tables.is_empty() {
        document.remove(key);
        return Ok(());
    }

    let old_tables = document
        .get(key)
        .and_then(toml_edit::Item::as_array_of_tables)
        .map(|tables| tables.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();

    let patched = new_tables
        .iter()
        .map(|new_table| {
            let stable_key = snippet_table_identity(new_table, binding_identity);
            let mut table = old_tables
                .iter()
                .find(|old_table| snippet_table_identity(old_table, binding_identity) == stable_key)
                .cloned()
                .unwrap_or_else(|| new_table.clone());
            for field in owned_fields {
                replace_table_item_preserving_decor(&mut table, field, new_table.get(field));
            }
            table
        })
        .collect::<toml_edit::ArrayOfTables>();
    document[key] = toml_edit::Item::ArrayOfTables(patched);
    Ok(())
}

fn snippet_table_identity(table: &toml_edit::Table, binding: bool) -> (String, Option<String>) {
    if binding {
        let kind = table
            .get("kind")
            .and_then(toml_edit::Item::as_str)
            .unwrap_or_default()
            .to_owned();
        let target = table
            .get("target_id")
            .and_then(toml_edit::Item::as_str)
            .map(str::to_owned);
        (kind, target)
    } else {
        (
            table
                .get("name")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or_default()
                .to_owned(),
            None,
        )
    }
}

fn replace_item_preserving_decor(
    document: &mut toml_edit::DocumentMut,
    key: &str,
    replacement: Option<&toml_edit::Item>,
) {
    let Some(replacement) = replacement else {
        document.remove(key);
        return;
    };
    let mut replacement = replacement.clone();
    if let (Some(old), Some(new)) = (document.get(key), replacement.as_value_mut())
        && let Some(old) = old.as_value()
    {
        *new.decor_mut() = old.decor().clone();
    }
    document[key] = replacement;
}

fn replace_table_item_preserving_decor(
    table: &mut toml_edit::Table,
    key: &str,
    replacement: Option<&toml_edit::Item>,
) {
    let Some(replacement) = replacement else {
        table.remove(key);
        return;
    };
    let mut replacement = replacement.clone();
    if let (Some(old), Some(new)) = (table.get(key), replacement.as_value_mut())
        && let Some(old) = old.as_value()
    {
        *new.decor_mut() = old.decor().clone();
    }
    table[key] = replacement;
}

fn to_definition(document: &SnippetTomlDocument) -> SnippetDefinition {
    SnippetDefinition {
        id: document.id.clone(),
        title: document.title.clone(),
        command: document.command.clone(),
        description: document.description.clone(),
        tags: document.tags.clone(),
        scope: document.scope,
        category: document.category.clone(),
        risk: document.risk.unwrap_or(SnippetRisk::Unknown),
        default_action: document
            .default_action
            .unwrap_or(SnippetDefaultAction::Insert),
        sort_order: document.sort_order,
        variables: document
            .variables
            .iter()
            .cloned()
            .map(SnippetVariableTomlEntry::into_domain)
            .collect(),
        context_bindings: document
            .context_bindings
            .iter()
            .cloned()
            .map(SnippetContextBindingTomlEntry::into_domain)
            .collect(),
        derived_from: document.derived_from.clone(),
    }
}

fn to_catalog_item(
    definition: SnippetDefinition,
    document: SnippetTomlDocument,
) -> SnippetCatalogItem {
    SnippetCatalogItem {
        id: definition.id,
        origin: SnippetCatalogOrigin::User,
        title: definition.title,
        description: definition.description.unwrap_or_default(),
        template: definition.command,
        category: definition.category.unwrap_or_else(|| "Uncategorized".to_owned()),
        pack: "mine".to_owned(),
        tags: definition.tags,
        scope: definition.scope,
        platforms: Vec::new(),
        shells: Vec::new(),
        capabilities: Vec::new(),
        risk: definition.risk,
        sensitive: definition.variables.iter().any(|variable| {
            variable.sensitive
                || variable.kind == dustterm_domain::commands::SnippetVariableKind::Secret
        }),
        duration: String::new(),
        default_action: definition.default_action,
        variables: definition.variables,
        context_bindings: definition.context_bindings,
        catalog_version: None,
        source_name: None,
        source_url: None,
        command_spec: None,
        owner: None,
        tested_version: None,
        derived_from: definition.derived_from,
        deprecated: false,
        favorite: false,
        use_count: 0,
        last_used_at_unix_ms: None,
        sort_order: definition.sort_order,
        updated_at: document.updated_at,
    }
}

fn snippet_matches(
    item: &SnippetCatalogItem,
    request: &SnippetCatalogListRequest,
    query: Option<&str>,
) -> bool {
    if request.origin.is_some_and(|origin| origin != item.origin)
        || request
            .scope
            .is_some_and(|scope| item.scope != scope && item.scope != SnippetScope::Any)
    {
        return false;
    }
    query.is_none_or(|query| {
        item.title.to_lowercase().contains(query)
            || item.description.to_lowercase().contains(query)
            || item.template.to_lowercase().contains(query)
            || item.category.to_lowercase().contains(query)
            || item
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(query))
            || item
                .capabilities
                .iter()
                .any(|capability| capability.to_lowercase().contains(query))
    })
}

fn pack_rank(pack: &str) -> u8 {
    match pack {
        "core" => 0,
        "mine" => 1,
        _ => 2,
    }
}

fn now_unix_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string()
}
