//! What a content edit changed, field by field, as its event records it.

use super::secret::hex;
use cardplan_core::card::{Card, TITLE_KEY, VERSION_KEY};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A string longer than this many characters is recorded as its length and hash.
const MAX_TEXT: usize = 200;

/// Groups the event tells about in its own keys (`links`, `merged_into`, `op`, the
/// states), or that are not content. The workflow holds the claim's hash, which no event
/// carries.
const ELSEWHERE: [&str; 4] = ["workflow", "lifecycle", "links", "audit"];

/// Adds `changes` to an edit event's `payload`: `{path, from, to}` for the title, then
/// for each field (`schema.field`, in path order) that differs between the two cards. A
/// missing value is null, as is each field of a cleared schema. Adds nothing when no
/// field differs.
pub(super) fn record(payload: &mut Value, old: &Card, new: &Card) {
    let mut changes = Vec::new();
    let mut add = |path: &str, from: &Value, to: &Value| {
        if from != to {
            changes.push(json!({ "path": path, "from": shown(from), "to": shown(to) }));
        }
    };
    add(
        TITLE_KEY,
        &Value::from(old.title.as_str()),
        &Value::from(new.title.as_str()),
    );
    let (from, to) = (fields_of(old), fields_of(new));
    let paths: BTreeSet<&String> = from.keys().chain(to.keys()).collect();
    for path in paths {
        add(
            path,
            from.get(path).copied().unwrap_or(&Value::Null),
            to.get(path).copied().unwrap_or(&Value::Null),
        );
    }
    if !changes.is_empty() {
        payload["changes"] = Value::from(changes);
    }
}

/// The card's content fields by path.
fn fields_of(card: &Card) -> BTreeMap<String, &Value> {
    card.fields
        .iter()
        .filter(|(name, _)| !ELSEWHERE.contains(&name.as_str()))
        .filter_map(|(name, group)| Some((name, group.as_object()?)))
        .flat_map(|(name, group)| {
            group
                .iter()
                .filter(|(field, _)| *field != VERSION_KEY)
                .map(move |(field, value)| (format!("{name}.{field}"), value))
        })
        .collect()
}

/// A value as an event keeps it: a long string, alone or in a list, as
/// `{chars, sha256}` (of its UTF-8 text, in hex); anything else as it is.
fn shown(value: &Value) -> Value {
    match value {
        Value::String(s) => {
            let chars = s.chars().count();
            if chars <= MAX_TEXT {
                return value.clone();
            }
            json!({ "chars": chars, "sha256": hex(&Sha256::digest(s.as_bytes())) })
        }
        Value::Array(items) => items.iter().map(shown).collect(),
        other => other.clone(),
    }
}
