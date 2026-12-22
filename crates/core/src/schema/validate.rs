use serde_json::{Map, Value};

use super::def::{scalar_matches, token};
use super::merge::contains;
use super::{DataSchema, FieldType, Format};
use crate::error::{Error, FieldError, FieldReason};

impl DataSchema {
    /// The value a write sends for this schema as the card stores it: each `date-time`
    /// becomes UTC, and everything else, also what does not fit its field, stays as
    /// sent for [`DataSchema::validate_request`] to judge.
    pub fn stored_form(&self, value: &Value) -> Value {
        let mut value = value.clone();
        let Some(obj) = value.as_object_mut() else {
            return value;
        };
        for (key, v) in obj {
            let Some(field) = self.fields.get(key) else {
                continue;
            };
            match v {
                Value::Array(items) => {
                    for item in items {
                        normalize(field.items.format, item);
                    }
                }
                v => normalize(field.format, v),
            }
        }
        value
    }

    /// Validates the value a write sends for this schema, at JSON Pointer `path`,
    /// in its [`DataSchema::stored_form`].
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
                    if let Some(reason) =
                        option_error(field.enum_values.as_ref(), field.format, value)
                    {
                        errors.push(error(at.clone(), reason));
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
                        } else if let Some(reason) =
                            option_error(field.items.enum_values.as_ref(), field.items.format, item)
                        {
                            errors.push(error(format!("{at}/{i}"), reason));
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

fn normalize(format: Option<Format>, value: &mut Value) {
    if let (Some(format), Some(text)) = (format, value.as_str())
        && let Some(stored) = format.normalize(text)
    {
        *value = Value::String(stored);
    }
}

/// Why a value of the right type is not one the `enum` and `format` allow.
fn option_error(
    enum_values: Option<&Vec<Value>>,
    format: Option<Format>,
    value: &Value,
) -> Option<FieldReason> {
    if let (Some(expected), Some(text)) = (format, value.as_str())
        && !expected.is_stored(text)
    {
        return Some(FieldReason::BadFormat { expected });
    }
    enum_values
        .is_some_and(|values| !contains(values, value))
        .then_some(FieldReason::NotInEnum)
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
