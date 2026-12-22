mod compat;
mod def;
mod merge;
mod validate;

use std::fmt;

use crate::import::time;

pub use compat::{
    check_compatible_change, check_initial_extension, check_plan_change, check_project_change,
};
pub(crate) use def::token;
pub use def::{FieldDef, Layer, Options, SchemaDef, check_field_name, check_schema_name};
pub use merge::{DataSchema, Field, check_type_roles, merge};

/// The `ifVersion` key of the card title, which belongs to no schema.
pub const TITLE_KEY: &str = "title";

/// The built-in schema the store fills on each write; it has no version.
pub const AUDIT_KEY: &str = "audit";

/// The built-in schema that holds the card's code. It is written once, when the card is
/// made, so writes never name its version.
pub const CODE_KEY: &str = "code";

/// Schema names the engine owns: built-in modules and the card title key.
pub const RESERVED_NAMES: &[&str] = &[
    TITLE_KEY,
    CODE_KEY,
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

/// What a string holds beyond being text, the `format` keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Format {
    /// A calendar day, `YYYY-MM-DD`.
    Date,
    /// A moment, kept in the one form the store's own times have (UTC, milliseconds).
    DateTime,
}

impl Format {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "date" => Self::Date,
            "date-time" => Self::DateTime,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::DateTime => "date-time",
        }
    }

    /// `text` in the form a card stores: a date as it is, a date-time of any offset as
    /// UTC. `None` when it is not a value of this format.
    pub fn normalize(self, text: &str) -> Option<String> {
        match self {
            Self::Date => time::is_date(text).then(|| text.to_owned()),
            Self::DateTime => time::normalize(text),
        }
    }

    /// Whether `text` is a value of this format in the form a card stores.
    pub fn is_stored(self, text: &str) -> bool {
        self.normalize(text).as_deref() == Some(text)
    }
}

/// What the engine reads a custom field as. Each role has a fixed type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    /// A role a plugin defines, by its name `<plugin>.<name>`. The registry knows whether
    /// the plugin is there and what type the role has.
    Plugin(String),
}

impl Role {
    /// The built-in roles.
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
        let of_plugin = || {
            let (plugin, name) = s.split_once('.')?;
            (valid_name(plugin) && valid_name(name)).then(|| Role::Plugin(s.to_owned()))
        };
        let mut built_in = Self::ALL.into_iter();
        built_in.find(|r| r.as_str() == s).or_else(of_plugin)
    }

    pub fn as_str(&self) -> &str {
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
            Role::Plugin(name) => name,
        }
    }

    /// The only field type a built-in role may be put on; `None` for a plugin's, whose
    /// type the plugin defines.
    pub fn field_type(&self) -> Option<FieldType> {
        match self {
            Role::Settled | Role::Asks | Role::Refs => Some(FieldType::Array(ScalarType::String)),
            Role::Plugin(_) => None,
            _ => Some(FieldType::Scalar(ScalarType::String)),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Module, type and role names: `[a-z][a-z0-9_]*`.
pub(crate) fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}
