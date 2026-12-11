mod compat;
mod def;
mod merge;
mod validate;

use std::fmt;

pub use compat::{
    check_compatible_change, check_initial_extension, check_plan_change, check_project_change,
};
pub(crate) use def::token;
pub use def::{FieldDef, Layer, SchemaDef, check_field_name, check_schema_name};
pub use merge::{DataSchema, Field, check_type_roles, merge};

/// The `ifVersion` key of the card title, which belongs to no schema.
pub const TITLE_KEY: &str = "title";

/// The built-in schema the store fills on each write; it has no version.
pub const AUDIT_KEY: &str = "audit";

/// Schema names the engine owns: built-in modules and the card title key.
pub const RESERVED_NAMES: &[&str] = &[
    TITLE_KEY,
    "plan",
    "type",
    "workflow",
    "lifecycle",
    "links",
    AUDIT_KEY,
    "decision",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScalarType {
    String,
    Integer,
    Number,
    Boolean,
}

impl ScalarType {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "string" => Self::String,
            "integer" => Self::Integer,
            "number" => Self::Number,
            "boolean" => Self::Boolean,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }
}

/// A field's type: a scalar, or an array of one scalar type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldType {
    Scalar(ScalarType),
    Array(ScalarType),
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scalar(s) => f.write_str(s.as_str()),
            Self::Array(s) => write!(f, "array<{}>", s.as_str()),
        }
    }
}

/// What the engine reads a custom field as. Each role has a fixed type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Prompt,
    TitleEn,
    Summary,
    Source,
    Refs,
    DoneWhen,
    Settled,
    Asks,
    Model,
    Effort,
}

impl Role {
    pub const ALL: [Role; 10] = [
        Role::Prompt,
        Role::TitleEn,
        Role::Summary,
        Role::Source,
        Role::Refs,
        Role::DoneWhen,
        Role::Settled,
        Role::Asks,
        Role::Model,
        Role::Effort,
    ];

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Prompt => "prompt",
            Role::TitleEn => "title_en",
            Role::Summary => "summary",
            Role::Source => "source",
            Role::Refs => "refs",
            Role::DoneWhen => "done_when",
            Role::Settled => "settled",
            Role::Asks => "asks",
            Role::Model => "model",
            Role::Effort => "effort",
        }
    }

    /// The only field type this role may be put on.
    pub fn field_type(self) -> FieldType {
        match self {
            Role::Settled | Role::Asks | Role::Refs => FieldType::Array(ScalarType::String),
            _ => FieldType::Scalar(ScalarType::String),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
