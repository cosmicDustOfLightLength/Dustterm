//! Preview, export without secrets and recoverable import of old JSON v1 snippets.

use std::{
    collections::HashSet,
    io::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};

use dustterm_domain::commands::{
    SnippetCatalogItem, SnippetCatalogListRequest, SnippetCatalogOrigin, SnippetContextBinding,
    SnippetContextBindingKind, SnippetDefaultAction, SnippetDefinition, SnippetRisk, SnippetScope,
    SnippetVariable, SnippetVariableKind, SnippetVariableRenderStrategy,
};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use super::{
    AppError, AppResult, CommandsService, MAX_SNIPPET_TRANSFER_BYTES, MAX_SNIPPET_TRANSFER_ITEMS,
    SnippetRepository,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnippetImportBatchRequest {
    pub batch_id: String,
    pub definitions: Vec<SnippetDefinition>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnippetImportReceipt {
    pub batch_id: String,
    pub imported_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnippetImportBatchState {
    NotCommitted,
    Committed(SnippetImportReceipt),
    OutcomeUnknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnippetImportCandidate {
    pub source_index: usize,
    pub definition: SnippetDefinition,
    pub title_conflicts: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnippetImportIssue {
    pub source_index: Option<usize>,
    pub message: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SnippetImportPreview {
    pub candidates: Vec<SnippetImportCandidate>,
    pub issues: Vec<SnippetImportIssue>,
}

pub async fn export_user_snippets_json(repository: &dyn SnippetRepository) -> AppResult<String> {
    let items = list_all_user_snippets(repository).await?;
    if items.len() > MAX_SNIPPET_TRANSFER_ITEMS {
        return Err(AppError::invalid("The snippet export exceeds the limit of 1,000 per batch"));
    }
    let snippets = items.iter().map(export_candidate).collect::<Vec<_>>();
    let document = SnippetTransferDocument {
        schema_version: 1,
        exported_at: utc_timestamp(),
        snippets,
    };
    let bytes = serialize_bounded_json(
        &document,
        true,
        "The snippet export exceeds the 32 MiB limit",
        "Serializing the snippet export failed",
    )?;
    String::from_utf8(bytes).map_err(|_| AppError::infrastructure("Encoding the snippet export failed"))
}

impl CommandsService {
    pub async fn preview_snippet_import(&self, source: &str) -> AppResult<SnippetImportPreview> {
        let existing = list_all_user_snippets(self.snippets.as_ref()).await?;
        Ok(preview_document(source, &existing))
    }

    pub async fn import_snippet_batch(
        &self,
        request: SnippetImportBatchRequest,
    ) -> AppResult<SnippetImportBatchState> {
        validate_batch_request(&request)?;
        self.snippets.commit_import_batch(request).await
    }

    pub async fn snippet_import_batch_status(
        &self,
        batch_id: String,
    ) -> AppResult<SnippetImportBatchState> {
        validate_batch_id(&batch_id)?;
        self.snippets.import_batch_status(batch_id).await
    }

    pub async fn export_user_snippets(&self) -> AppResult<String> {
        export_user_snippets_json(self.snippets.as_ref()).await
    }
}

async fn list_all_user_snippets(
    repository: &dyn SnippetRepository,
) -> AppResult<Vec<SnippetCatalogItem>> {
    repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::User),
            limit: None,
            ..SnippetCatalogListRequest::default()
        })
        .await
}

fn preview_document(source: &str, existing: &[SnippetCatalogItem]) -> SnippetImportPreview {
    if source.len() > MAX_SNIPPET_TRANSFER_BYTES {
        return invalid_document("The import file exceeds the 32 MiB limit");
    }
    let root: Value = match serde_json::from_str(source) {
        Ok(value) => value,
        Err(_) => return invalid_document("The import file is not valid JSON"),
    };
    let Some(object) = root.as_object() else {
        return invalid_document("The import file version or structure is not supported");
    };
    if object.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return invalid_document("The import file version or structure is not supported");
    }
    let Some(rows) = object.get("snippets").and_then(Value::as_array) else {
        return invalid_document("The import file version or structure is not supported");
    };
    if rows.len() > MAX_SNIPPET_TRANSFER_ITEMS {
        return invalid_document("At most 1,000 snippets can be imported at once");
    }

    let mut preview = SnippetImportPreview::default();
    let mut titles = existing
        .iter()
        .map(|item| normalize_title(&item.title))
        .collect::<HashSet<_>>();
    for (index, row) in rows.iter().enumerate() {
        match parse_candidate(row, index) {
            Ok(definition) => {
                let title_conflicts = !titles.insert(normalize_title(&definition.title));
                preview.candidates.push(SnippetImportCandidate {
                    source_index: index,
                    definition,
                    title_conflicts,
                });
            }
            Err(message) => preview.issues.push(SnippetImportIssue {
                source_index: Some(index),
                message: message.to_owned(),
            }),
        }
    }
    preview
}

fn normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn parse_candidate(value: &Value, source_index: usize) -> Result<SnippetDefinition, &'static str> {
    let Some(object) = value.as_object() else {
        return Err("Not an object");
    };
    let title = text(object.get("title"));
    let command = text(object.get("command"));
    if title.is_empty() || command.is_empty() {
        return Err("The title and command cannot be empty");
    }
    if contains_sensitive_literal(&command) {
        return Err("The command seems to contain a plain-text credential");
    }
    let scope = match object.get("scope").and_then(Value::as_str) {
        Some("any") => SnippetScope::Any,
        Some("local") => SnippetScope::Local,
        Some("ssh") => SnippetScope::Ssh,
        _ => return Err("The scope is invalid"),
    };
    let risk = match object.get("risk").and_then(Value::as_str) {
        Some("inspect") => SnippetRisk::Inspect,
        Some("change") => SnippetRisk::Change,
        Some("destructive") => SnippetRisk::Destructive,
        Some("unknown") => SnippetRisk::Unknown,
        _ => return Err("The risk type is invalid"),
    };
    let default_action = match object.get("defaultAction").and_then(Value::as_str) {
        Some("insert") => SnippetDefaultAction::Insert,
        Some("run") => SnippetDefaultAction::Run,
        _ => return Err("The default action is invalid"),
    };
    let variables = parse_variables(object.get("variables"))?;
    let context_bindings = parse_context_bindings(object.get("contextBindings"))?;
    let tags = object
        .get("tags")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .take(12)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let definition = SnippetDefinition {
        id: uuid::Uuid::new_v4().to_string(),
        title,
        command,
        description: Some(text(object.get("description"))),
        tags,
        sort_order: source_index as i64,
        scope,
        category: Some(or_default_text(object.get("category"), "custom")),
        risk,
        default_action,
        variables,
        context_bindings,
        derived_from: optional_text(object.get("derivedFrom")),
    };
    definition
        .validate()
        .map_err(|_| "A snippet field, variable or template placeholder failed validation")?;
    Ok(definition)
}

fn parse_variables(value: Option<&Value>) -> Result<Vec<SnippetVariable>, &'static str> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    rows.iter().map(parse_variable).collect()
}

fn parse_variable(value: &Value) -> Result<SnippetVariable, &'static str> {
    let Some(object) = value.as_object() else {
        return Err("The variable definition is invalid or has a sensitive default value");
    };
    let kind = match object.get("kind").and_then(Value::as_str) {
        Some("text") => SnippetVariableKind::Text,
        Some("path") => SnippetVariableKind::Path,
        Some("port") => SnippetVariableKind::Port,
        Some("integer") => SnippetVariableKind::Integer,
        Some("host") => SnippetVariableKind::Host,
        Some("url") => SnippetVariableKind::Url,
        Some("service") => SnippetVariableKind::Service,
        Some("container") => SnippetVariableKind::Container,
        Some("enum") => SnippetVariableKind::Enum,
        Some("secret") => SnippetVariableKind::Secret,
        Some("raw") => SnippetVariableKind::Raw,
        _ => return Err("The variable definition is invalid or has a sensitive default value"),
    };
    let render_strategy = match object.get("renderStrategy").and_then(Value::as_str) {
        Some("shellArg") => SnippetVariableRenderStrategy::ShellArg,
        Some("validatedRaw") => SnippetVariableRenderStrategy::ValidatedRaw,
        Some("literal") => SnippetVariableRenderStrategy::Literal,
        _ => return Err("The variable definition is invalid or has a sensitive default value"),
    };
    let suggestions = object
        .get("suggestions")
        .and_then(Value::as_array)
        .filter(|items| items.iter().all(Value::is_string))
        .ok_or("The variable definition is invalid or has a sensitive default value")?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let default_value = optional_raw_text(object.get("defaultValue"))?;
    let sensitive = object
        .get("sensitive")
        .and_then(Value::as_bool)
        .ok_or("The variable definition is invalid or has a sensitive default value")?;
    let variable = SnippetVariable {
        name: text(object.get("name")),
        label: text(object.get("label")),
        description: text(object.get("description")),
        kind,
        required: object
            .get("required")
            .and_then(Value::as_bool)
            .ok_or("The variable definition is invalid or has a sensitive default value")?,
        default_value,
        suggestions,
        validation: optional_raw_text(object.get("validation"))?,
        render_strategy,
        sensitive,
    };
    if (kind == SnippetVariableKind::Secret || sensitive)
        && (variable
            .default_value
            .as_deref()
            .is_some_and(|value| !value.is_empty())
            || !variable.suggestions.is_empty())
    {
        return Err("The variable definition is invalid or has a sensitive default value");
    }
    Ok(variable)
}

fn parse_context_bindings(
    value: Option<&Value>,
) -> Result<Vec<SnippetContextBinding>, &'static str> {
    let Some(rows) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    rows.iter()
        .map(|row| {
            let Some(object) = row.as_object() else {
                return Err("The context binding is invalid");
            };
            let kind = match object.get("kind").and_then(Value::as_str) {
                Some("global") => SnippetContextBindingKind::Global,
                Some("workspace") => SnippetContextBindingKind::Workspace,
                Some("host") => SnippetContextBindingKind::Host,
                Some("hostGroup") => SnippetContextBindingKind::HostGroup,
                _ => return Err("The context binding is invalid"),
            };
            let target_id = optional_raw_text(object.get("targetId"))?;
            Ok(SnippetContextBinding { kind, target_id })
        })
        .collect()
}

fn export_candidate(item: &SnippetCatalogItem) -> SnippetTransferCandidate {
    let variables = item
        .variables
        .iter()
        .map(|variable| {
            let sensitive = variable.kind == SnippetVariableKind::Secret || variable.sensitive;
            SnippetTransferVariable {
                name: variable.name.clone(),
                label: variable.label.clone(),
                description: variable.description.clone(),
                kind: variable.kind,
                required: variable.required,
                default_value: (!sensitive).then(|| variable.default_value.clone()),
                suggestions: if sensitive {
                    Vec::new()
                } else {
                    variable.suggestions.clone()
                },
                validation: variable.validation.clone(),
                render_strategy: variable.render_strategy,
                sensitive: variable.sensitive,
            }
        })
        .collect();
    SnippetTransferCandidate {
        title: item.title.clone(),
        command: item.template.clone(),
        description: item.description.clone(),
        tags: item.tags.clone(),
        scope: item.scope,
        category: item.category.clone(),
        risk: item.risk,
        default_action: item.default_action,
        variables,
        context_bindings: item.context_bindings.clone(),
        derived_from: item.derived_from.clone(),
    }
}

fn validate_batch_request(request: &SnippetImportBatchRequest) -> AppResult<()> {
    validate_batch_id(&request.batch_id)?;
    if request.definitions.is_empty() || request.definitions.len() > MAX_SNIPPET_TRANSFER_ITEMS {
        return Err(AppError::invalid("The number of imported snippets is invalid"));
    }
    let mut ids = HashSet::with_capacity(request.definitions.len());
    for definition in &request.definitions {
        if !ids.insert(definition.id.as_str()) {
            return Err(AppError::invalid("An imported snippet identifier is duplicated"));
        }
        validate_transfer_definition(definition)?;
    }
    let _ = serialize_bounded_json(
        &request.definitions,
        false,
        "The snippet import batch exceeds the 32 MiB limit",
        "Serializing the snippet batch failed",
    )?;
    Ok(())
}

fn validate_batch_id(batch_id: &str) -> AppResult<()> {
    if batch_id.is_empty()
        || batch_id.chars().count() > 160
        || batch_id
            .chars()
            .any(|value| value.is_control() || matches!(value, '/' | '\\'))
    {
        return Err(AppError::invalid("The snippet import batch identifier is invalid"));
    }
    Ok(())
}

fn validate_transfer_definition(definition: &SnippetDefinition) -> AppResult<()> {
    definition
        .validate()
        .map_err(|_| AppError::invalid("An imported snippet failed definition validation"))?;
    if contains_sensitive_literal(&definition.command) {
        return Err(AppError::invalid("An imported snippet command seems to contain a plain-text credential"));
    }
    if definition.id.trim().is_empty()
        || definition.id.chars().count() > 160
        || definition
            .id
            .chars()
            .any(|value| value.is_control() || matches!(value, '/' | '\\'))
    {
        return Err(AppError::invalid("An imported snippet identifier is invalid"));
    }
    Ok(())
}

fn contains_sensitive_literal(command: &str) -> bool {
    let command = command.replace("{{ ", "{{").replace(" }}", "}}");
    static PRIVATE_KEY: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)-----BEGIN [A-Z ]*PRIVATE KEY-----").expect("The fixed private key scan expression must compile")
    });
    static BEARER: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)\bBearer\s+([^\s'";]{8,})"#).expect("The fixed bearer scan expression must compile")
    });
    static ASSIGNMENT: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)\b(password|passwd|token|api[_-]?key|secret|key[_-]?passphrase)\s*[:=]\s*([^\s'";,]{4,})"#)
            .expect("The fixed credential assignment scan expression must compile")
    });
    static PROVIDER_TOKEN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:sk|ghp|github_pat|xox[baprs])[-_][A-Za-z0-9_-]{12,}\b")
            .expect("The fixed service token scan expression must compile")
    });
    let placeholders =
        Regex::new(r"\{\{\s*[A-Za-z][A-Za-z0-9_]*\s*\}\}").expect("The fixed template variable expression must compile");
    let scrubbed = placeholders.replace_all(&command, "[variable]");
    PRIVATE_KEY.is_match(&scrubbed)
        || BEARER
            .captures(&scrubbed)
            .and_then(|captures| captures.get(1))
            .is_some_and(|token| token.as_str() != "[variable]")
        || ASSIGNMENT
            .captures(&scrubbed)
            .and_then(|captures| captures.get(2))
            .is_some_and(|value| value.as_str() != "[variable]")
        || PROVIDER_TOKEN.is_match(&scrubbed)
}

fn invalid_document(message: &str) -> SnippetImportPreview {
    SnippetImportPreview {
        candidates: Vec::new(),
        issues: vec![SnippetImportIssue {
            source_index: None,
            message: message.to_owned(),
        }],
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SnippetTransferDocument {
    schema_version: u32,
    exported_at: String,
    snippets: Vec<SnippetTransferCandidate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SnippetTransferCandidate {
    title: String,
    command: String,
    description: String,
    tags: Vec<String>,
    scope: SnippetScope,
    category: String,
    risk: SnippetRisk,
    default_action: SnippetDefaultAction,
    variables: Vec<SnippetTransferVariable>,
    context_bindings: Vec<SnippetContextBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    derived_from: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SnippetTransferVariable {
    name: String,
    label: String,
    description: String,
    kind: SnippetVariableKind,
    required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_value: Option<Option<String>>,
    suggestions: Vec<String>,
    validation: Option<String>,
    render_strategy: SnippetVariableRenderStrategy,
    sensitive: bool,
}

fn serialize_bounded_json<T: Serialize>(
    value: &T,
    pretty: bool,
    too_large: &'static str,
    serialization_error: &'static str,
) -> AppResult<Vec<u8>> {
    let mut writer = BoundedJsonWriter::new(MAX_SNIPPET_TRANSFER_BYTES);
    let result = if pretty {
        serde_json::to_writer_pretty(&mut writer, value)
    } else {
        serde_json::to_writer(&mut writer, value)
    };
    if result.is_err() {
        return if writer.exceeded {
            Err(AppError::invalid(too_large))
        } else {
            Err(AppError::infrastructure(serialization_error))
        };
    }
    Ok(writer.bytes)
}

struct BoundedJsonWriter {
    bytes: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedJsonWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(4 * 1024),
            max_bytes,
            exceeded: false,
        }
    }
}

impl Write for BoundedJsonWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() > self.max_bytes.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "snippet JSON byte budget exceeded",
            ));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn utc_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn or_default_text(value: Option<&Value>, default: &str) -> String {
    let value = text(value);
    if value.is_empty() {
        default.to_owned()
    } else {
        value
    }
}

fn optional_text(value: Option<&Value>) -> Option<String> {
    let value = text(value);
    (!value.is_empty()).then_some(value)
}

fn optional_raw_text(value: Option<&Value>) -> Result<Option<String>, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err("The variable definition is invalid or has a sensitive default value"),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/snippet_transfer.rs"]
mod tests;
