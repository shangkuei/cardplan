use std::fmt;

use crate::schema::{FieldType, Format, Role};

/// A rejected write or schema change. Each variant maps to one API error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A field value does not match its schema (422 `field_invalid`).
    FieldInvalid(Vec<FieldError>),
    /// A schema definition or change is not allowed (422 `schema_incompatible`).
    SchemaIncompatible(Vec<Incompatibility>),
    /// `ifVersion` lacks a key that the write changes (400 `if_version_missing`).
    IfVersionMissing(Vec<String>),
    /// `ifVersion` names a key this card does not know (400 `if_version_unknown`).
    IfVersionUnknown(Vec<String>),
    /// `ifVersion` does not match the stored version (409 `version_conflict`).
    VersionConflict(Vec<VersionMismatch>),
}

impl Error {
    /// Builds [`Error::SchemaIncompatible`] with its issues sorted by path; use it instead of
    /// the bare variant. Issues at one path keep the order they came in.
    pub fn schema_incompatible(mut issues: Vec<Incompatibility>) -> Error {
        issues.sort_by_cached_key(|issue| path_key(&issue.path));
        Error::SchemaIncompatible(issues)
    }

    /// The stable error code sent to clients.
    pub fn code(&self) -> &'static str {
        match self {
            Error::FieldInvalid(_) => "field_invalid",
            Error::SchemaIncompatible(_) => "schema_incompatible",
            Error::IfVersionMissing(_) => "if_version_missing",
            Error::IfVersionUnknown(_) => "if_version_unknown",
            Error::VersionConflict(_) => "version_conflict",
        }
    }

    /// The HTTP status that goes with [`Error::code`].
    pub fn status(&self) -> u16 {
        match self {
            Error::FieldInvalid(_) | Error::SchemaIncompatible(_) => 422,
            Error::IfVersionMissing(_) | Error::IfVersionUnknown(_) => 400,
            Error::VersionConflict(_) => 409,
        }
    }
}

/// Sorts JSON Pointer paths segment by segment: array indexes first, as numbers, then keys as
/// text. An index is `0` or ASCII digits without a leading zero.
pub(crate) fn path_key(path: &str) -> Vec<(bool, usize, String)> {
    path.split('/')
        .map(|segment| {
            let is_index = segment == "0"
                || (!segment.is_empty()
                    && !segment.starts_with('0')
                    && segment.bytes().all(|b| b.is_ascii_digit()));
            // Without leading zeros, the longer number is the larger one.
            let digits = if is_index { segment.len() } else { 0 };
            (!is_index, digits, segment.to_owned())
        })
        .collect()
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for Error {}

/// One invalid value, at a JSON Pointer path such as `/fields/extra/model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub path: String,
    pub reason: FieldReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldReason {
    /// A schema value that is not a JSON object.
    NotAnObject,
    /// A value that must be a JSON array, such as `links.items`.
    NotAnArray,
    /// A key the schema does not declare.
    Unknown,
    /// The request carries `_v`, which only the server writes.
    VersionNotWritable,
    /// A field only the server writes, such as a card's plan or archive time.
    ServerManaged,
    /// A required field has no value.
    Required,
    WrongType {
        expected: FieldType,
    },
    NotInEnum,
    /// A string that is not a value of the field's `format`.
    BadFormat {
        expected: Format,
    },
    TooLong {
        max: u64,
    },
    TooManyItems {
        max: u64,
    },
}

/// One reason a schema definition or change is refused, at a path inside the
/// definition such as `/properties/model/type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incompatibility {
    /// The plan whose extension conflicts, when the check spans plans.
    pub plan: Option<String>,
    pub path: String,
    pub reason: IncompatibleReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncompatibleReason {
    /// The definition is not a JSON object, or a part of it has the wrong shape.
    Malformed,
    /// A keyword outside the supported subset.
    UnsupportedKeyword(String),
    /// A schema or field name outside `[a-z][a-z0-9_]*`.
    BadName,
    /// A schema name taken by the card title, a built-in or a plugin.
    ReservedName,
    /// A field without a type, or a type outside the subset.
    BadType,
    /// A keyword that does not apply to the field's type, or to a field with a `format`.
    KeywordNotForType(String),
    /// An `enum` value that does not match the field's type or `format`.
    BadEnumValue,
    /// A keyword only the project layer may set (`title`, `description`).
    KeywordNotForLayer(String),
    UnknownRole(String),
    /// A `format` outside the supported ones.
    UnknownFormat(String),
    /// The project and plan layers give one field different formats.
    FormatConflict,
    RoleTypeMismatch {
        role: Role,
        expected: FieldType,
    },
    /// A role used by more than one field of the merged schemas of one type.
    DuplicateRole(Role),
    /// The project and plan layers give one field different roles.
    RoleConflict,
    /// `required` names a field that is not declared.
    RequiredUnknown,
    /// A plan layer without a project schema of the same name.
    NoProjectSchema,
    /// A plan layer field that neither layer gives a type.
    MissingType,
    TypeChanged,
    FieldRemoved,
    RequiredAdded,
    EnumNarrowed,
    /// An `enum` with no values: written empty, or both layers set one and
    /// they share no value.
    EmptyEnum,
    /// `maxLength` or `maxItems` changed after creation.
    LimitChanged(String),
    /// A change outside the allowed list (new optional fields, new enum
    /// values, `x-indexed`, `x-role`); names the keyword.
    ChangeNotAllowed(String),
    /// A type setting names a type that does not exist.
    UnknownType(String),
    /// A type both the project layer and a plan layer define.
    TypeExists,
    /// A type setting names a data schema that is not defined.
    UnknownSchema(String),
    /// Existing cards do not satisfy the definition; lists their codes.
    CardsDoNotConform(Vec<String>),
    /// A type that has cards is missing from new type settings.
    TypeInUse,
    /// A type that has cards no longer applies this data schema.
    SchemaRemoved(String),
    /// Existing finish links leave the new `finish_targets`; lists the source cards.
    LinksDoNotConform(Vec<String>),
    /// A type's `modules` names a plugin that is not registered.
    UnknownModule(String),
    /// A type lists a plugin that requires this one, without listing it.
    ModuleNotListed(String),
    /// A type lists a plugin that needs this role, which none of its fields has.
    RoleNotProvided(String),
    /// A type that has cards no longer lists this plugin.
    ModuleRemoved(String),
}

/// An `ifVersion` key whose value differs from the stored version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMismatch {
    pub key: String,
    pub expected: u64,
    pub actual: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(paths: &[&str]) -> Vec<String> {
        let issues = paths.iter().map(|path| Incompatibility {
            plan: None,
            path: (*path).to_owned(),
            reason: IncompatibleReason::Malformed,
        });
        match Error::schema_incompatible(issues.collect()) {
            Error::SchemaIncompatible(issues) => issues.into_iter().map(|i| i.path).collect(),
            other => panic!("expected schema_incompatible, got {other:?}"),
        }
    }

    #[test]
    fn paths_sort_by_segment_with_indexes_as_numbers_before_keys() {
        let want = [
            "",
            "/a",
            "/a/0",
            "/a/2",
            "/a/10",
            "/a/99999999999999999999",
            "/a/100000000000000000000",
            "/a/b",
            "/a-b",
        ];
        let mut shuffled = want;
        shuffled.reverse();
        assert_eq!(sorted(&shuffled), want);
    }

    #[test]
    fn only_plain_digits_without_a_leading_zero_are_indexes() {
        assert_eq!(
            sorted(&["/١", "/01", "/+1", "/", "/10", "/2"]),
            ["/2", "/10", "/", "/+1", "/01", "/١"]
        );
    }
}
