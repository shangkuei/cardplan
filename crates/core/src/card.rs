use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::error::{Error, FieldError, FieldReason, VersionMismatch};
pub use crate::schema::{AUDIT_KEY, CODE_KEY, TITLE_KEY};
use crate::schema::{DataSchema, RESERVED_NAMES, Role};

/// The key under which each schema value stores its version.
pub const VERSION_KEY: &str = "_v";

/// A card's code: an uppercase ASCII letter, then up to 15 uppercase ASCII letters or digits.
pub fn valid_code(code: &str) -> bool {
    let mut chars = code.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && code.len() <= 16
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// A card: an id, a title and fields grouped by schema, the project-unique code among
/// them. Each schema value in `fields` carries its own `_v`; the title has `title_v`.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub id: i64,
    pub title: String,
    pub title_v: u64,
    pub fields: Map<String, Value>,
}

impl Card {
    /// A card with only its code and title, each at version 1.
    pub fn new(id: i64, code: &str, title: &str) -> Card {
        Card {
            id,
            title: title.to_owned(),
            title_v: 1,
            fields: Map::from_iter([(
                CODE_KEY.to_owned(),
                serde_json::json!({ VERSION_KEY: 1, "value": code }),
            )]),
        }
    }

    /// The card's code, empty when the card holds none.
    pub fn code(&self) -> &str {
        self.fields
            .get(CODE_KEY)
            .and_then(|c| c.get("value"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// Every version key with its current version: the title and each schema
    /// that has a `_v`, tombstones included. Not the code, which no write changes.
    pub fn versions(&self) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::from([(TITLE_KEY.to_owned(), self.title_v)]);
        for (name, value) in &self.fields {
            if [TITLE_KEY, AUDIT_KEY, CODE_KEY].contains(&name.as_str()) {
                continue;
            }
            if let Ok(Some(v)) = stored_version(value) {
                out.insert(name.clone(), v);
            }
        }
        out
    }

    /// Whether `name` holds only a version: a cleared schema.
    pub fn is_tombstone(&self, name: &str) -> bool {
        self.fields
            .get(name)
            .and_then(Value::as_object)
            .is_some_and(|o| o.len() == 1 && o.contains_key(VERSION_KEY))
    }

    /// The stored value of `name`, or `None` when absent or a tombstone.
    pub fn live(&self, name: &str) -> Option<&Value> {
        if self.is_tombstone(name) {
            None
        } else {
            self.fields.get(name)
        }
    }

    /// Replaces a data schema value and bumps its version. `null` or `{}`
    /// clears it, leaving a tombstone so the version keeps counting up.
    /// Validate the request first, and write only schemas the write changes,
    /// since each call bumps the version; `null` members are dropped. A value that
    /// is neither `null` nor an object is refused and nothing changes.
    pub fn write_data_schema(&mut self, name: &str, value: &Value) -> Result<(), Error> {
        let path = format!("/fields/{}", name.replace('~', "~0").replace('/', "~1"));
        if RESERVED_NAMES.contains(&name) {
            return Err(Error::FieldInvalid(vec![FieldError {
                path,
                reason: FieldReason::Unknown,
            }]));
        }
        if !(value.is_null() || value.is_object()) {
            return Err(Error::FieldInvalid(vec![FieldError {
                path,
                reason: FieldReason::NotAnObject,
            }]));
        }
        let stored = match self.fields.get(name).map(stored_version) {
            None | Some(Ok(None)) => 0,
            Some(Ok(Some(v))) => v,
            Some(Err(())) => return Err(stuck(name, 0)),
        };
        let next = stored.checked_add(1).ok_or_else(|| stuck(name, stored))?;
        let mut stored: Map<String, Value> = value
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, v)| !v.is_null() && *k != VERSION_KEY)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        stored.insert(VERSION_KEY.to_owned(), Value::from(next));
        self.fields.insert(name.to_owned(), Value::Object(stored));
        Ok(())
    }

    /// Sets the title and bumps its version.
    pub fn set_title(&mut self, title: &str) -> Result<(), Error> {
        self.title_v = self
            .title_v
            .checked_add(1)
            .ok_or_else(|| stuck(TITLE_KEY, self.title_v))?;
        self.title = title.to_owned();
        Ok(())
    }

    /// Checks a write's `ifVersion` against this card. `applied` names the
    /// schemas the card's effective type applies after the write; `changed`
    /// is every key the write names, whether or not its value changes, and
    /// each is compared. Known keys the write does not name are ignored.
    pub fn check_if_version(
        &self,
        applied: &[&str],
        changed: &BTreeSet<String>,
        if_version: &BTreeMap<String, u64>,
    ) -> Result<(), Error> {
        let current = self.versions();
        // `audit` is filled by the store and never versioned.
        let changed: BTreeSet<String> = changed
            .iter()
            .filter(|k| *k != AUDIT_KEY)
            .cloned()
            .collect();
        let known = |k: &String| {
            ![AUDIT_KEY, CODE_KEY].contains(&k.as_str())
                && (current.contains_key(k)
                    || self.fields.contains_key(k)
                    || applied.contains(&k.as_str())
                    || changed.contains(k))
        };
        let unknown: Vec<String> = if_version.keys().filter(|k| !known(k)).cloned().collect();
        if !unknown.is_empty() {
            return Err(Error::IfVersionUnknown(unknown));
        }
        let missing: Vec<String> = changed
            .iter()
            .filter(|k| !if_version.contains_key(k.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(Error::IfVersionMissing(missing));
        }
        let conflicts: Vec<VersionMismatch> = changed
            .iter()
            .filter_map(|key| {
                let expected = if_version[key.as_str()];
                // A stored version that cannot be read never matches.
                let unreadable = key != TITLE_KEY
                    && self.fields.get(key.as_str()).map(stored_version) == Some(Err(()));
                let actual = if unreadable {
                    u64::MAX
                } else {
                    current.get(key.as_str()).copied().unwrap_or(0)
                };
                (unreadable || expected != actual).then(|| VersionMismatch {
                    key: key.clone(),
                    expected,
                    actual,
                })
            })
            .collect();
        if conflicts.is_empty() {
            Ok(())
        } else {
            Err(Error::VersionConflict(conflicts))
        }
    }
}

impl Card {
    /// The values of the role-tagged fields in `schemas`: the schemas the
    /// card's type applies, then those of its modules, already
    /// checked with [`crate::module::Registry::check_role_providers`]. A role
    /// belongs to the first schema that declares it, even when the card has
    /// no value there. Empty strings, empty arrays and `null` count as no
    /// value, and tombstones count as absent.
    pub fn roles(&self, schemas: &[&DataSchema]) -> BTreeMap<Role, Value> {
        let mut out = BTreeMap::new();
        let mut taken = BTreeSet::new();
        for schema in schemas {
            let value = self.live(&schema.name);
            for (name, field) in &schema.fields {
                let Some(role) = &field.role else { continue };
                if !taken.insert(role) {
                    continue;
                }
                let Some(v) = value.and_then(|value| value.get(name)) else {
                    continue;
                };
                let empty = match v {
                    Value::Null => true,
                    Value::String(s) => s.is_empty(),
                    Value::Array(a) => a.is_empty(),
                    _ => false,
                };
                if !empty {
                    out.insert(role.clone(), v.clone());
                }
            }
        }
        out
    }
}

/// The stored version of a schema value: `Ok(None)` when it has none,
/// `Err(())` when `_v` is present but not a version the server could write.
pub(crate) fn stored_version(value: &Value) -> Result<Option<u64>, ()> {
    let Some(v) = value.get(VERSION_KEY) else {
        return Ok(None);
    };
    // The server writes integers; accept a whole float a store may return.
    v.as_u64()
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.fract() == 0.0 && *f >= 0.0 && *f < 2f64.powi(53))
                .map(|f| f as u64)
        })
        .map(Some)
        .ok_or(())
}

/// A conflict no `ifVersion` can satisfy, for a version that cannot advance.
fn stuck(key: &str, expected: u64) -> Error {
    Error::VersionConflict(vec![VersionMismatch {
        key: key.to_owned(),
        expected,
        actual: u64::MAX,
    }])
}
