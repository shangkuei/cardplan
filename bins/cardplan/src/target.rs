//! Naming projects, plans and schemas on the command line.
//!
//! A plan's full reference is `PROJECT/PLAN`; a bare `PLAN` takes the default project
//! (`CARDPLAN_PROJECT`, then `cardplan use`).

/// The most characters a project or plan slug holds.
const MAX_SLUG_CHARS: usize = 64;

/// 1 to 64 lowercase ASCII letters, digits and inner hyphens, as the server accepts.
pub fn valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SLUG_CHARS
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// A schema name's shape: a lowercase ASCII letter, then lowercase letters, digits or
/// `_`. The server checks the rest (reserved names).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The longest card code.
const MAX_CODE_CHARS: usize = 16;

/// A card code: an uppercase ASCII letter, then up to 15 uppercase letters or digits.
pub fn valid_code(code: &str) -> bool {
    let mut chars = code.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && code.len() <= MAX_CODE_CHARS
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// A card, named by its project and its code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRef {
    pub project: String,
    pub code: String,
}

impl CardRef {
    /// `PROJECT/CODE`.
    pub fn full(&self) -> String {
        format!("{}/{}", self.project, self.code)
    }
}

/// `PROJECT/CODE`, or `CODE` in the default project.
pub fn card(arg: &str, default: Option<&str>) -> Result<CardRef, String> {
    let (project, code) = split(arg, default)?;
    if !valid_code(&code) {
        return Err(format!("`{code}` is not a card code"));
    }
    Ok(CardRef { project, code })
}

/// A plan, named by its project and its own slug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRef {
    pub project: String,
    pub plan: String,
}

impl PlanRef {
    /// `PROJECT/PLAN`.
    pub fn full(&self) -> String {
        format!("{}/{}", self.project, self.plan)
    }

    /// The base API path of the plan's schema layer: a GET lists its merged schemas and a
    /// PUT to `{path}/{name}` writes one. Every command that reads or writes a plan's
    /// schemas builds its path here.
    pub fn schemas_path(&self) -> String {
        format!("/api/v1/schemas/{}/plans/{}", self.project, self.plan)
    }
}

/// The project `given`, or the default one when none is given.
pub fn project(given: Option<&str>, default: Option<&str>) -> Result<String, String> {
    let slug = given.or(default).ok_or_else(|| {
        "no project given: name one, set CARDPLAN_PROJECT or run `cardplan use PROJECT`".to_owned()
    })?;
    if !valid_slug(slug) {
        return Err(format!("`{slug}` is not a project slug"));
    }
    Ok(slug.to_owned())
}

/// `PROJECT/PLAN`, or `PLAN` in the default project.
pub fn plan(arg: &str, default: Option<&str>) -> Result<PlanRef, String> {
    let (project, plan) = split(arg, default)?;
    if !valid_slug(&plan) {
        return Err(format!("`{plan}` is not a plan slug"));
    }
    Ok(PlanRef { project, plan })
}

fn split(arg: &str, default: Option<&str>) -> Result<(String, String), String> {
    match arg.split_once('/') {
        Some((p, rest)) if !rest.contains('/') => Ok((project(Some(p), None)?, rest.to_owned())),
        Some(_) => Err(format!("`{arg}` has more than one `/`")),
        None => Ok((project(None, default)?, arg.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_references_are_refused() {
        for bad in ["demo/Round", "demo/-r", "a/b/c"] {
            assert!(plan(bad, None).is_err(), "{bad}");
        }
        assert_eq!(plan("round4", Some("demo")).unwrap().full(), "demo/round4");
        assert_eq!(card("C12", Some("demo")).unwrap().full(), "demo/C12");
        assert_eq!(card("other/C1", Some("demo")).unwrap().full(), "other/C1");
        for bad in ["c1", "1C", "demo/C-1", "ABCDEFGHIJKLMNOPQ"] {
            assert!(card(bad, Some("demo")).is_err(), "{bad}");
        }
    }
}
