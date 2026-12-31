//! Snippet catalog: exact lookup, paging and the snapshot used for a run.

use dustterm_domain::{
    commands::{
        SnippetApplicabilityAssessment, SnippetCatalogItem, SnippetCatalogListRequest,
        SnippetCatalogOrigin, SnippetDefinition, SnippetPreference, SnippetPreferenceKey,
        SnippetScope, assess_snippet_applicability,
    },
    connections::RemoteShellDialect,
    preferences::ConfigRevision,
    sessions::{SessionLifecycle, SessionOwner},
};
use serde::{Deserialize, Serialize};

use super::{
    AppError, AppResult, CommandsService, SnippetPreferenceAvailability, validate_catalog_id,
};
use crate::sessions::{SessionFilter, UiSessionBinding};

const MAX_CATALOG_PAGE_SIZE: usize = 100;
const MAX_PREFERENCE_BATCH: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetCatalogSection {
    Common,
    Mine,
    Library,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetCatalogPageRequest {
    pub section: SnippetCatalogSection,
    pub query: Option<String>,
    pub scope: Option<SnippetScope>,
    pub page_size: usize,
    pub cursor: Option<SnippetCatalogCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetCatalogCursor {
    offset: usize,
    fingerprint: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetCatalogPage {
    pub items: Vec<SnippetCatalogItem>,
    pub total: usize,
    pub next_cursor: Option<SnippetCatalogCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetCatalogPageOutcome {
    Page(SnippetCatalogPage),
    StaleCursor,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum SnippetCatalogRevision {
    User(ConfigRevision),
    Builtin {
        catalog_version: Option<String>,
        content_fingerprint: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetExecutionCatalogSnapshot {
    pub key: SnippetPreferenceKey,
    pub definition: SnippetDefinition,
    pub platforms: Vec<String>,
    pub shells: Vec<String>,
    pub revision: SnippetCatalogRevision,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetApplicabilityProjection {
    pub platforms: Vec<String>,
    pub shells: Vec<String>,
    pub assessment: SnippetApplicabilityAssessment,
}

impl CommandsService {
    pub async fn get_snippet_catalog_item(
        &self,
        key: SnippetPreferenceKey,
    ) -> AppResult<Option<SnippetCatalogItem>> {
        validate_catalog_id(&key.snippet_id)?;
        let Some(item) = self
            .snippets
            .get_catalog_item(key.origin, key.snippet_id)
            .await?
        else {
            return Ok(None);
        };
        let mut decorated = decorate_catalog_preferences(self, vec![item]).await?;
        Ok(decorated.pop())
    }

    pub async fn get_snippet_execution_snapshot(
        &self,
        key: SnippetPreferenceKey,
    ) -> AppResult<Option<SnippetExecutionCatalogSnapshot>> {
        validate_catalog_id(&key.snippet_id)?;
        match key.origin {
            SnippetCatalogOrigin::User => {
                let Some(versioned) = self
                    .snippets
                    .get_user_versioned(key.snippet_id.clone())
                    .await?
                else {
                    return Ok(None);
                };
                let revision = versioned
                    .revision
                    .ok_or_else(|| AppError::conflict("The user snippet has no revision and cannot run safely"))?;
                Ok(Some(SnippetExecutionCatalogSnapshot {
                    key,
                    definition: versioned.definition,
                    platforms: Vec::new(),
                    shells: Vec::new(),
                    revision: SnippetCatalogRevision::User(revision),
                }))
            }
            SnippetCatalogOrigin::Builtin => {
                let Some(item) = self
                    .snippets
                    .get_catalog_item(key.origin, key.snippet_id.clone())
                    .await?
                else {
                    return Ok(None);
                };
                let definition = definition_from_catalog_item(&item);
                let content_fingerprint = stable_fingerprint(&format!(
                    "{definition:?}\nplatforms={:?}\nshells={:?}",
                    item.platforms, item.shells
                ));
                Ok(Some(SnippetExecutionCatalogSnapshot {
                    key,
                    definition,
                    platforms: item.platforms,
                    shells: item.shells,
                    revision: SnippetCatalogRevision::Builtin {
                        catalog_version: item.catalog_version,
                        content_fingerprint,
                    },
                }))
            }
        }
    }

    pub async fn snippet_applicability(
        &self,
        key: SnippetPreferenceKey,
        binding: Option<UiSessionBinding>,
    ) -> AppResult<Option<SnippetApplicabilityProjection>> {
        let Some(snapshot) = self.get_snippet_execution_snapshot(key).await? else {
            return Ok(None);
        };
        let shell_dialect = match binding.as_ref() {
            Some(binding) if !snapshot.platforms.is_empty() || !snapshot.shells.is_empty() => {
                self.bound_shell_dialect(binding).await?
            }
            _ => None,
        };
        let assessment = assess_snippet_applicability(
            snapshot.key.origin,
            &snapshot.platforms,
            &snapshot.shells,
            shell_dialect,
        );
        Ok(Some(SnippetApplicabilityProjection {
            platforms: snapshot.platforms,
            shells: snapshot.shells,
            assessment,
        }))
    }

    async fn bound_shell_dialect(
        &self,
        binding: &UiSessionBinding,
    ) -> AppResult<Option<RemoteShellDialect>> {
        if !matches!(&binding.owner, SessionOwner::Ui { .. }) {
            return Ok(None);
        }
        let Some(session) = self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == binding.session_id)
        else {
            return Ok(None);
        };
        if session.lifecycle != SessionLifecycle::Running || session.owner != binding.owner {
            return Ok(None);
        }
        let context = self
            .sessions
            .terminal_command_context(binding.session_id.clone())
            .await?;
        if context.session_id != binding.session_id
            || context.owner != binding.owner
            || context.session_generation != binding.session_generation
        {
            return Ok(None);
        }
        Ok(Some(context.shell_dialect))
    }

    /// `shown` gives the text that the user sees for a text of a built-in snippet, so the search
    /// finds it in the language of the interface too.
    pub async fn list_snippet_page(
        &self,
        request: SnippetCatalogPageRequest,
        shown: fn(&str) -> String,
    ) -> AppResult<SnippetCatalogPageOutcome> {
        if request
            .query
            .as_ref()
            .is_some_and(|query| query.chars().count() > 256)
        {
            return Err(AppError::invalid("The snippet keyword is too long"));
        }
        let page_size = request.page_size.clamp(1, MAX_CATALOG_PAGE_SIZE);
        let mut all_items = self
            .snippets
            .list(SnippetCatalogListRequest {
                limit: None,
                ..SnippetCatalogListRequest::default()
            })
            .await?;
        all_items = decorate_catalog_preferences(self, all_items).await?;
        Ok(build_catalog_page(all_items, &request, page_size, shown))
    }
}

fn build_catalog_page(
    all_items: Vec<SnippetCatalogItem>,
    request: &SnippetCatalogPageRequest,
    page_size: usize,
    shown: fn(&str) -> String,
) -> SnippetCatalogPageOutcome {
    let fingerprint = page_fingerprint(&all_items, request, page_size);
    let fallback = if request.section == SnippetCatalogSection::Common
        && request
            .query
            .as_deref()
            .is_none_or(|query| query.trim().is_empty())
    {
        all_items
            .iter()
            .filter(|item| {
                item.origin == SnippetCatalogOrigin::Builtin
                    && item.pack == "core"
                    && request
                        .scope
                        .is_none_or(|scope| item.scope == scope || item.scope == SnippetScope::Any)
            })
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let query = request
        .query
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_lowercase);
    let mut matching = select_catalog_items(all_items, request, query.as_deref(), shown);
    if request.section == SnippetCatalogSection::Common && query.is_none() {
        let mut common = matching
            .drain(..)
            .enumerate()
            .filter(|(_, item)| item.favorite || item.use_count > 0)
            .collect::<Vec<_>>();
        if common.is_empty() {
            matching = fallback;
        } else {
            common.sort_by(|(left_index, left), (right_index, right)| {
                right
                    .favorite
                    .cmp(&left.favorite)
                    .then_with(|| right.last_used_at_unix_ms.cmp(&left.last_used_at_unix_ms))
                    .then_with(|| right.use_count.cmp(&left.use_count))
                    .then_with(|| left_index.cmp(right_index))
            });
            matching = common.into_iter().map(|(_, item)| item).collect();
        }
    }
    let total = matching.len();
    let offset = match &request.cursor {
        Some(cursor) if cursor.fingerprint != fingerprint || cursor.offset > total => {
            return SnippetCatalogPageOutcome::StaleCursor;
        }
        Some(cursor) => cursor.offset,
        None => 0,
    };
    let end = offset.saturating_add(page_size).min(total);
    let items = matching
        .into_iter()
        .skip(offset)
        .take(end - offset)
        .collect();
    let next_cursor = (end < total).then_some(SnippetCatalogCursor {
        offset: end,
        fingerprint,
    });
    SnippetCatalogPageOutcome::Page(SnippetCatalogPage {
        items,
        total,
        next_cursor,
    })
}

pub(super) async fn decorate_catalog_preferences(
    service: &CommandsService,
    items: Vec<SnippetCatalogItem>,
) -> AppResult<Vec<SnippetCatalogItem>> {
    decorate_with_repository(service.snippet_preferences.as_deref(), items).await
}

async fn decorate_with_repository(
    repository: Option<&dyn super::SnippetPreferenceRepository>,
    mut items: Vec<SnippetCatalogItem>,
) -> AppResult<Vec<SnippetCatalogItem>> {
    let Some(repository) = repository else {
        return Ok(items);
    };
    if repository.availability() != SnippetPreferenceAvailability::Available {
        return Ok(items);
    }
    for chunk in items.chunks_mut(MAX_PREFERENCE_BATCH) {
        let keys = chunk
            .iter()
            .map(|item| SnippetPreferenceKey {
                origin: item.origin,
                snippet_id: item.id.clone(),
            })
            .collect();
        let preferences = repository.list(keys).await?;
        apply_preferences(chunk, preferences);
    }
    Ok(items)
}

fn apply_preferences(items: &mut [SnippetCatalogItem], preferences: Vec<SnippetPreference>) {
    for item in items {
        let preference = preferences.iter().find(|preference| {
            preference.key.origin == item.origin && preference.key.snippet_id == item.id
        });
        if let Some(preference) = preference {
            item.favorite = preference.favorite;
            item.use_count = preference.use_count;
            item.last_used_at_unix_ms = preference.last_used_at_unix_ms;
        }
    }
}

fn select_catalog_items(
    items: Vec<SnippetCatalogItem>,
    request: &SnippetCatalogPageRequest,
    query: Option<&str>,
    shown: fn(&str) -> String,
) -> Vec<SnippetCatalogItem> {
    items
        .into_iter()
        .filter(|item| {
            let scope_matches = request
                .scope
                .is_none_or(|scope| item.scope == scope || item.scope == SnippetScope::Any);
            let section_matches = query.is_some()
                || match request.section {
                    SnippetCatalogSection::Common => true,
                    SnippetCatalogSection::Mine => item.origin == SnippetCatalogOrigin::User,
                    SnippetCatalogSection::Library => item.origin == SnippetCatalogOrigin::Builtin,
                };
            scope_matches && section_matches && query.is_none_or(|query| matches_query(item, query, shown))
        })
        .collect()
}

fn matches_query(item: &SnippetCatalogItem, query: &str, shown: fn(&str) -> String) -> bool {
    let shown_matches = item.origin == SnippetCatalogOrigin::Builtin
        && [&item.title, &item.description, &item.category]
            .into_iter()
            .any(|text| shown(text).to_lowercase().contains(query));
    shown_matches
        || item.id.to_lowercase().contains(query)
        || item.title.to_lowercase().contains(query)
        || item.description.to_lowercase().contains(query)
        || item.template.to_lowercase().contains(query)
        || item.category.to_lowercase().contains(query)
        || item.pack.to_lowercase().contains(query)
        || item
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(query))
        || item
            .capabilities
            .iter()
            .any(|capability| capability.to_lowercase().contains(query))
}

fn page_fingerprint(
    items: &[SnippetCatalogItem],
    request: &SnippetCatalogPageRequest,
    page_size: usize,
) -> u64 {
    let mut hasher = FingerprintHasher::default();
    hasher.write(
        format!(
            "section={:?};query={:?};scope={:?};pageSize={page_size};",
            request.section, request.query, request.scope
        )
        .as_bytes(),
    );
    for item in items {
        hasher.write(format!("{item:?}\0").as_bytes());
    }
    hasher.finish()
}

fn stable_fingerprint(value: &str) -> u64 {
    let mut hasher = FingerprintHasher::default();
    hasher.write(value.as_bytes());
    hasher.finish()
}

#[derive(Debug)]
struct FingerprintHasher(u64);

impl Default for FingerprintHasher {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl FingerprintHasher {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) fn definition_from_catalog_item(item: &SnippetCatalogItem) -> SnippetDefinition {
    SnippetDefinition {
        id: item.id.clone(),
        title: item.title.clone(),
        command: item.template.clone(),
        description: Some(item.description.clone()),
        tags: item.tags.clone(),
        sort_order: item.sort_order,
        scope: item.scope,
        category: Some(item.category.clone()),
        risk: item.risk,
        default_action: item.default_action,
        variables: item.variables.clone(),
        context_bindings: item.context_bindings.clone(),
        derived_from: item.derived_from.clone(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/snippet_catalog_page.rs"]
mod tests;
