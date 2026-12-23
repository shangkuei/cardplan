//! Workflows as clients write and read them:
//! `{initial, states: [{key, label, class, rules?}], transitions: [{from, to, by?, rules?}]}`.

use super::{RuleDef, StateClass, StateDef, TransitionDef, Workflow, WorkflowDef, WorkflowError};
use crate::module::{Caller, valid_name};
use serde_json::{Map, Value, json};

/// Why a written workflow is refused: where, as a JSON pointer, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowIssue {
    pub path: String,
    pub reason: String,
}

/// The most characters a state key may hold.
const MAX_KEY: usize = 64;

fn issue<T>(path: &str, reason: impl Into<String>) -> Result<T, WorkflowIssue> {
    Err(WorkflowIssue {
        path: path.to_owned(),
        reason: reason.into(),
    })
}

type Object = Map<String, Value>;

/// The object at `path`, holding only `allowed` keys.
fn object<'a>(value: &'a Value, path: &str, allowed: &[&str]) -> Result<&'a Object, WorkflowIssue> {
    let Some(map) = value.as_object() else {
        return issue(path, "expected an object");
    };
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => {
            let key = key.replace('~', "~0").replace('/', "~1");
            issue(&format!("{path}/{key}"), "unknown field")
        }
        None => Ok(map),
    }
}

fn text(map: &Object, path: &str, key: &str) -> Result<String, WorkflowIssue> {
    match map.get(key).and_then(Value::as_str) {
        Some(text) => Ok(text.to_owned()),
        None => issue(&format!("{path}/{key}"), "expected text"),
    }
}

/// Reads each item of the list at `key` with `read`; a list left out is empty when it is
/// not `required`.
fn list<T>(
    map: &Object,
    path: &str,
    key: &str,
    required: bool,
    read: impl Fn(&Value, &str) -> Result<T, WorkflowIssue>,
) -> Result<Vec<T>, WorkflowIssue> {
    let path = format!("{path}/{key}");
    match map.get(key) {
        None if !required => Ok(vec![]),
        Some(Value::Array(items)) => (items.iter().enumerate())
            .map(|(i, item)| read(item, &format!("{path}/{i}")))
            .collect(),
        _ => issue(&path, "expected a list"),
    }
}

fn rule(value: &Value, path: &str) -> Result<RuleDef, WorkflowIssue> {
    match RuleDef::from_json(value) {
        Some(rule) => Ok(rule),
        None => issue(
            path,
            "expected a rule: its name under `rule`, and its settings",
        ),
    }
}

/// The rules at `path`, none of them twice.
fn rule_list(map: &Object, path: &str) -> Result<Vec<RuleDef>, WorkflowIssue> {
    let rules = list(map, path, "rules", false, rule)?;
    match (1..rules.len()).find(|i| rules[..*i].contains(&rules[*i])) {
        Some(i) => issue(
            &format!("{path}/rules/{i}"),
            WorkflowError::DuplicateRule(rules[i].rule.clone()).to_string(),
        ),
        None => Ok(rules),
    }
}

fn state(value: &Value, path: &str) -> Result<StateDef, WorkflowIssue> {
    let map = object(value, path, &["key", "label", "class", "rules"])?;
    let key = text(map, path, "key")?;
    if !valid_name(&key) || key.len() > MAX_KEY {
        let reason =
            "expected a lowercase letter, then up to 63 lowercase letters, digits or underscores";
        return issue(&format!("{path}/key"), reason);
    }
    let Some(class) = StateClass::parse(&text(map, path, "class")?) else {
        return issue(
            &format!("{path}/class"),
            "expected open, active, done or parked",
        );
    };
    Ok(StateDef {
        key,
        label: text(map, path, "label")?,
        class,
        rules: rule_list(map, path)?,
    })
}

fn caller(value: &Value, path: &str) -> Result<Caller, WorkflowIssue> {
    match value.as_str() {
        Some("session") => Ok(Caller::Session),
        Some("owner") => Ok(Caller::Owner),
        _ => issue(path, "expected session or owner"),
    }
}

fn transition(value: &Value, path: &str) -> Result<TransitionDef, WorkflowIssue> {
    let map = object(value, path, &["from", "to", "by", "rules"])?;
    // In one order and without repeats, as a stored transition reads.
    let mut by = vec![Caller::Session, Caller::Owner];
    if map.contains_key("by") {
        let named = list(map, path, "by", true, caller)?;
        by.retain(|c| named.contains(c));
    }
    Ok(TransitionDef {
        from: text(map, path, "from")?,
        to: text(map, path, "to")?,
        by,
        rules: rule_list(map, path)?,
    })
}

impl Workflow {
    /// Reads the workflow `name` as clients write it.
    pub fn from_json(name: &str, value: &Value) -> Result<Self, WorkflowIssue> {
        let map = object(value, "", &["initial", "states", "transitions"])?;
        let def = WorkflowDef {
            name: name.to_owned(),
            states: list(map, "", "states", true, state)?,
            initial: text(map, "", "initial")?,
            transitions: list(map, "", "transitions", true, transition)?,
        };
        Self::new(def).or_else(|e| {
            use WorkflowError as E;
            let path = match e {
                E::EmptyName | E::DuplicateRule(_) => "",
                E::EmptyStateKey | E::ReservedStateKey | E::DuplicateState(_) | E::NoDoneState => {
                    "/states"
                }
                E::UnknownInitial(_) | E::InitialNotOpen(_) => "/initial",
                E::UnknownTransitionState(_)
                | E::SelfTransition(_)
                | E::DuplicateTransition { .. }
                | E::NobodyMayTake { .. } => "/transitions",
            };
            issue(path, e.to_string())
        })
    }

    /// The workflow as clients read it, without its name. Each transition says who may
    /// take it, and each state and transition lists its rules.
    pub fn to_json(&self) -> Value {
        let states: Vec<Value> = (self.states().iter())
            .map(|s| {
                json!({
                    "key": s.key, "label": s.label, "class": s.class.as_str(),
                    "rules": rules(&s.rules),
                })
            })
            .collect();
        let transitions: Vec<Value> = (self.transitions().iter())
            .map(|t| {
                let by = |c: &Caller| match c {
                    Caller::Session => "session",
                    Caller::Owner => "owner",
                };
                json!({
                    "from": t.from, "to": t.to, "by": t.by.iter().map(by).collect::<Vec<_>>(),
                    "rules": rules(&t.rules),
                })
            })
            .collect();
        json!({"initial": self.initial(), "states": states, "transitions": transitions})
    }
}

fn rules(rules: &[RuleDef]) -> Vec<Value> {
    rules.iter().map(RuleDef::to_json).collect()
}

impl RuleDef {
    /// The rule as [`RuleDef::from_json`] reads it.
    pub fn to_json(&self) -> Value {
        let mut out = self.settings.clone();
        out.insert("rule".to_owned(), self.rule.as_str().into());
        Value::Object(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ANY_STATE;
    use super::*;

    fn written() -> Value {
        json!({
            "initial": "todo",
            "states": [
                {"key": "todo", "label": "還沒開", "class": "open"},
                {"key": "doing", "label": "進行中", "class": "active"},
                {"key": "done", "label": "完成", "class": "done",
                 "rules": [{"rule": "require_field", "field": "workflow.pr"}]},
            ],
            "transitions": [
                {"from": "todo", "to": "doing"},
                {"from": ANY_STATE, "to": "done", "by": ["owner"]},
            ],
        })
    }

    #[test]
    fn a_workflow_reads_back_as_written() {
        let read = Workflow::from_json("own", &written()).unwrap();
        assert_eq!(read.name(), "own");
        let shown = read.to_json();
        assert_eq!(shown["transitions"][1]["by"], json!(["owner"]));
        assert_eq!(shown["transitions"][0]["by"], json!(["session", "owner"]));
        assert_eq!(shown["states"][2]["rules"], written()["states"][2]["rules"]);
        assert_eq!(Workflow::from_json("own", &shown).unwrap(), read);
        let mut other = written();
        other["transitions"][0]["by"] = json!(["owner", "session", "owner"]);
        assert_eq!(Workflow::from_json("own", &other).unwrap(), read);
        for builtin in Workflow::builtins() {
            Workflow::from_json(builtin.name(), &builtin.to_json()).unwrap();
        }
    }

    #[test]
    fn a_refusal_names_the_place() {
        for (pointer, value, path) in [
            ("/states", json!({}), "/states"),
            ("/states/0/key", json!("To do"), "/states/0/key"),
            ("/states/0/key", json!("a".repeat(65)), "/states/0/key"),
            ("/states/0/class", json!("later"), "/states/0/class"),
            ("/states/0/label", json!(1), "/states/0/label"),
            ("/states/2/rules", json!(["x"]), "/states/2/rules/0"),
            ("/states/2/class", json!("active"), "/states"),
            ("/states/1/key", json!("todo"), "/states"),
            ("/transitions/1/by", json!(["robot"]), "/transitions/1/by/0"),
            ("/transitions/1/by", json!([]), "/transitions"),
            ("/transitions/1/by", json!(null), "/transitions/1/by"),
            ("/transitions/0/to", json!("gone"), "/transitions"),
            (
                "/transitions/0",
                json!({"from": "todo", "to": "done", "x~/": 1}),
                "/transitions/0/x~0~1",
            ),
            ("/initial", json!("doing"), "/initial"),
        ] {
            let mut body = written();
            *body.pointer_mut(pointer).unwrap_or(&mut Value::Null) = value.clone();
            if body.pointer(pointer).is_none() {
                let (parent, key) = pointer.rsplit_once('/').unwrap();
                body.pointer_mut(parent).unwrap()[key] = value;
            }
            let refused = Workflow::from_json("own", &body).unwrap_err();
            assert_eq!(refused.path, path, "{pointer}: {}", refused.reason);
        }
    }
}
