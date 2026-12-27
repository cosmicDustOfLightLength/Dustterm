//! Changes only known settings; comments and unknown keys stay.

use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

use dustterm_application::AppResult;

use super::{KeybindingPreference, SettingsSnapshot};

pub(super) fn apply_settings_snapshot(
    document: &mut DocumentMut,
    settings: &SettingsSnapshot,
) -> AppResult<()> {
    let mut projected = super::serialize_settings_document(settings)?;
    let projected_bindings = projected.as_table_mut().remove("keybindings");
    expand_projected_inline_tables(projected.as_table_mut());
    if settings.terminal.legacy_color_scheme_missing
        && let Some(terminal) = projected.get_mut("terminal").and_then(Item::as_table_mut)
    {
        terminal.remove("colorScheme");
    }
    merge_table(document.as_table_mut(), projected.as_table());

    if let Some(projected_bindings) = projected_bindings {
        merge_keybindings(
            &mut document["keybindings"],
            &projected_bindings,
            &settings.keybindings,
        );
    }
    Ok(())
}

fn expand_projected_inline_tables(table: &mut Table) {
    let keys = table
        .iter()
        .map(|(key, _)| key.to_owned())
        .collect::<Vec<_>>();
    for key in keys {
        let Some(item) = table.get_mut(&key) else {
            continue;
        };
        if let Item::Value(Value::InlineTable(inline)) = item {
            let mut nested = std::mem::take(inline).into_table();
            expand_projected_inline_tables(&mut nested);
            *item = Item::Table(nested);
        }
        match item {
            Item::Table(nested) => expand_projected_inline_tables(nested),
            Item::ArrayOfTables(rows) => {
                for row in rows.iter_mut() {
                    expand_projected_inline_tables(row);
                }
            }
            _ => {}
        }
    }
}

fn merge_table(existing: &mut Table, projected: &Table) {
    let fields = projected
        .iter()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect::<Vec<_>>();
    for (key, incoming) in fields {
        match existing.get_mut(&key) {
            Some(current) => merge_item(current, incoming),
            None => {
                existing.insert(&key, incoming);
            }
        }
    }
}

fn merge_item(existing: &mut Item, mut projected: Item) {
    if projected.as_table().is_some() && matches!(existing, Item::Value(Value::InlineTable(_))) {
        expand_existing_inline_table(existing);
    }
    match (existing, &mut projected) {
        (Item::Table(current), Item::Table(incoming)) => merge_table(current, incoming),
        (Item::ArrayOfTables(current), Item::ArrayOfTables(incoming)) => {
            merge_array_of_tables(current, incoming)
        }
        (Item::Value(current), Item::Value(incoming)) => {
            preserve_value_decor(current, incoming);
            preserve_array_value_decor(current, incoming);
            *current = incoming.clone();
        }
        (current, _) => *current = projected,
    }
}

fn expand_existing_inline_table(item: &mut Item) {
    let expanded = match item {
        Item::Value(Value::InlineTable(inline)) => {
            Some(Item::Table(std::mem::take(inline).into_table()))
        }
        _ => None,
    };
    if let Some(expanded) = expanded {
        *item = expanded;
    }
}

fn merge_array_of_tables(existing: &mut ArrayOfTables, projected: &ArrayOfTables) {
    let mut merged = Vec::with_capacity(projected.len());
    for incoming in projected.iter() {
        let identity = table_identity(incoming);
        let previous = identity.and_then(|identity| {
            existing
                .iter()
                .find(|table| table_identity(table) == Some(identity))
        });
        if let Some(previous) = previous {
            let mut table = previous.clone();
            merge_table(&mut table, incoming);
            merged.push(table);
        } else {
            merged.push(incoming.clone());
        }
    }
    existing.clear();
    existing.extend(merged);
}

fn table_identity(table: &Table) -> Option<&str> {
    table
        .get("action")
        .and_then(Item::as_value)
        .and_then(Value::as_str)
        .or_else(|| {
            table
                .get("id")
                .and_then(Item::as_value)
                .and_then(Value::as_str)
        })
}

fn merge_keybindings(existing: &mut Item, projected: &Item, bindings: &[KeybindingPreference]) {
    if let Some(existing_rows) = existing.as_array_of_tables_mut() {
        for binding in bindings {
            if let Some(current) = existing_rows
                .iter_mut()
                .find(|row| table_identity(row) == Some(binding.action.as_str()))
            {
                merge_keybinding_table(current, binding);
            } else if let Some(incoming) = projected_keybinding_table(projected, &binding.action) {
                existing_rows.push(incoming);
            }
        }
        return;
    }

    if let Some(existing_rows) = existing.as_value_mut().and_then(Value::as_array_mut) {
        for binding in bindings {
            if let Some(current) = existing_rows.iter_mut().find_map(|row| {
                let inline = row.as_inline_table_mut()?;
                (inline_table_identity(inline) == Some(binding.action.as_str())).then_some(inline)
            }) {
                merge_keybinding_inline_table(current, binding);
            } else if let Some(incoming) = projected_keybinding_value(projected, &binding.action) {
                existing_rows.push(incoming);
            }
        }
        return;
    }

    *existing = projected.clone();
}

fn merge_keybinding_table(row: &mut Table, binding: &KeybindingPreference) {
    for (key, value) in keybinding_values(binding) {
        let incoming = toml_edit::value(value.to_owned());
        match row.get_mut(key) {
            Some(existing) => merge_item(existing, incoming),
            None => {
                row.insert(key, incoming);
            }
        }
    }
}

fn merge_keybinding_inline_table(row: &mut InlineTable, binding: &KeybindingPreference) {
    for (key, value) in keybinding_values(binding) {
        let mut incoming = Value::from(value.to_owned());
        match row.get_mut(key) {
            Some(existing) => {
                preserve_value_decor(existing, &mut incoming);
                *existing = incoming;
            }
            None => {
                row.insert(key, incoming);
            }
        }
    }
}

fn keybinding_values(binding: &KeybindingPreference) -> Vec<(&'static str, &str)> {
    let mut values: Vec<(&'static str, &str)> = vec![
        ("binding", binding.binding.as_str()),
        ("windowsBinding", binding.windows_binding.as_str()),
        ("macBinding", binding.mac_binding.as_str()),
    ];
    if let Some(value) = binding.linux_binding.as_deref() {
        values.push(("linuxBinding", value));
    }
    values
}

fn projected_keybinding_table(projected: &Item, action: &str) -> Option<Table> {
    if let Some(rows) = projected.as_array_of_tables() {
        return rows
            .iter()
            .find(|row| table_identity(row) == Some(action))
            .cloned();
    }
    projected.as_value()?.as_array()?.iter().find_map(|value| {
        let inline = value.as_inline_table()?;
        (inline_table_identity(inline) == Some(action)).then(|| inline.clone().into_table())
    })
}

fn projected_keybinding_value(projected: &Item, action: &str) -> Option<Value> {
    if let Some(rows) = projected.as_value().and_then(Value::as_array) {
        return rows
            .iter()
            .find(|value| {
                value
                    .as_inline_table()
                    .is_some_and(|inline| inline_table_identity(inline) == Some(action))
            })
            .cloned();
    }
    projected
        .as_array_of_tables()?
        .iter()
        .find(|row| table_identity(row) == Some(action))
        .map(|row| Value::InlineTable(row.clone().into_inline_table()))
}

fn inline_table_identity(table: &InlineTable) -> Option<&str> {
    table
        .get("action")
        .and_then(Value::as_str)
        .or_else(|| table.get("id").and_then(Value::as_str))
}

fn preserve_value_decor(existing: &Value, projected: &mut Value) {
    *projected.decor_mut() = existing.decor().clone();
}

fn preserve_array_value_decor(existing: &Value, projected: &mut Value) {
    let (Some(old_array), Some(new_array)) = (existing.as_array(), projected.as_array_mut()) else {
        return;
    };
    let old_values = old_array.iter().collect::<Vec<_>>();
    for new_value in new_array.iter_mut() {
        let Some(old_value) = old_values
            .iter()
            .find(|old_value| old_value.to_string() == new_value.to_string())
        else {
            continue;
        };
        *new_value.decor_mut() = old_value.decor().clone();
    }
}
