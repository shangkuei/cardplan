use serde_json::{Map, Value};

use super::def::{scalar_matches, token};
use super::merge::contains;
use super::{DataSchema, FieldType};
use crate::error::{Error, FieldError, FieldReason};

impl DataSchema {
    /// Validates the value a write sends for this schema, at JSON Pointer `path`.
    /// `null`, `{}` and an object of only `null`s clear the schema and are
    /// accepted here; whether the
    /// card may be left without it is checked on the result with
    /// [`DataSchema::validate_value`].
    pub fn validate_request(&self, value: &Value, path: &str) -> Result<(), Error> {
        match value {
            Value::Null => Ok(()),
            // All nulls clear the schema: keep the per-key checks, but the
            // required check applies to the card that results.
            Value::Object(obj) if obj.values().all(Value::is_null) => finish(
                self.check_object(obj, path, false)
                    .into_iter()
                    .filter(|e| e.reason != FieldReason::Required)
                    .collect(),
            ),
            Value::Object(obj) => finish(self.check_object(obj, path, false)),
            _ => finish(vec![error(path.into(), FieldReason::NotAnObject)]),
        }
    }

    /// Validates a card's stored value for this schema (`None` when absent or
    /// only a tombstone). The stored `_v` is ignored.
    pub fn validate_value(&self, value: Option<&Value>, path: &str) -> Result<(), Error> {
        match value {
            None | Some(Value::Null) => finish(
                self.required
                    .iter()
                    .map(|r| error(format!("{path}/{}", token(r)), FieldReason::Required))
                    .collect(),
            ),
            Some(Value::Object(obj)) => finish(self.check_object(obj, path, true)),
            Some(_) => finish(vec![error(path.into(), FieldReason::NotAnObject)]),
        }
    }

    fn check_object(&self, obj: &Map<String, Value>, path: &str, stored: bool) -> Vec<FieldError> {
        let mut errors = Vec::new();
        for (key, value) in obj {
            let at = format!("{path}/{}", token(key));
            if key == "_v" {
                if !stored {
                    errors.push(error(at, FieldReason::VersionNotWritable));
                }
                continue;
            }
            let Some(field) = self.fields.get(key) else {
                errors.push(error(at, FieldReason::Unknown));
                continue;
            };
            if value.is_null() {
                continue;
            }
            match field.ty {
                FieldType::Scalar(s) => {
                    if !scalar_matches(s, value) {
                        errors.push(error(at, FieldReason::WrongType { expected: field.ty }));
                        continue;
                    }
                    if let Some(values) = &field.enum_values
                        && !contains(values, value)
                    {
                        errors.push(error(at.clone(), FieldReason::NotInEnum));
                    }
                    if let (Some(max), Some(s)) = (field.max_length, value.as_str())
                        && s.chars().count() as u64 > max
                    {
                        errors.push(error(at, FieldReason::TooLong { max }));
                    }
                }
                FieldType::Array(s) => {
                    let Some(items) = value.as_array() else {
                        errors.push(error(at, FieldReason::WrongType { expected: field.ty }));
                        continue;
                    };
                    for (i, item) in items.iter().enumerate() {
                        if !scalar_matches(s, item) {
                            errors.push(error(
                                format!("{at}/{i}"),
                                FieldReason::WrongType {
                                    expected: FieldType::Scalar(s),
                                },
                            ));
                        }
                    }
                    if let Some(max) = field.max_items
                        && items.len() as u64 > max
                    {
                        errors.push(error(at, FieldReason::TooManyItems { max }));
                    }
                }
            }
        }
        for name in &self.required {
            if obj.get(name).is_none_or(Value::is_null) {
                errors.push(error(
                    format!("{path}/{}", token(name)),
                    FieldReason::Required,
                ));
            }
        }
        errors
    }
}

fn error(path: String, reason: FieldReason) -> FieldError {
    FieldError { path, reason }
}

fn finish(errors: Vec<FieldError>) -> Result<(), Error> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::FieldInvalid(errors))
    }
}
