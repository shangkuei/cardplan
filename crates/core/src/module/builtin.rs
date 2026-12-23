use serde_json::Value;

use super::links::Links;
use super::schema::{AUDIT, CODE, LIFECYCLE, PLAN, TYPE, WORKFLOW};
use super::{
    ADD_INBOX, CardModule, Effect, InboxKind, ModuleSchema, NOTE_MAX_LENGTH, Operation,
    RECORD_DECISION, REQUIRE_FIELD, ReadSpec, Reject, RulePlace, SettingsIssue, Source,
    WriteContext, builtin_schema, known_settings, valid_name,
};
use crate::card::{Card, valid_code};
use crate::schema::{CODE_KEY, RESERVED_NAMES};
use crate::workflow::{RuleDef, StateClass, Workflow};

/// The built-in modules in hook order.
pub(super) fn modules() -> Vec<Box<dyn CardModule>> {
    vec![
        Box::new(Code),
        Box::new(Plan),
        Box::new(Type),
        Box::new(WorkflowModule),
        Box::new(Lifecycle),
        Box::new(Links),
        Box::new(Audit),
        Box::new(Decision),
    ]
}

/// The settings of `require_field`.
const FIELD: &str = "field";
const THIS_WRITE: &str = "this_write";
/// The settings of `add_inbox`.
const KIND: &str = "kind";
const TEXT: &str = "text";
/// The card fields a status write can send, as `<schema>.<field>`.
pub(crate) const PR_FIELD: &str = "workflow.pr";
pub(crate) const NOTE_FIELD: &str = "workflow.note";

fn refused(key: &str, detail: &str) -> Result<(), SettingsIssue> {
    Err(SettingsIssue {
        key: key.into(),
        detail: detail.into(),
    })
}

/// Whether a write other than the server's own can give `path` a value before a card
/// moves. The fields of data schemas and plugins are not known here, so any well-formed
/// name outside the built-in schemas passes.
fn can_require(path: &str) -> bool {
    let Some((schema, field)) = path.split_once('.') else {
        return false;
    };
    match builtin_schema(schema) {
        // A merged card takes no status write.
        Some(s) => {
            let mut fields = s.fields.iter();
            schema != "lifecycle" && fields.any(|f| f.name == field && !f.server_managed)
        }
        None => valid_name(schema) && valid_name(field) && !RESERVED_NAMES.contains(&schema),
    }
}

/// Whether `value` counts as filled in: not `null`, a blank string or an empty array.
fn filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

fn invalid(module: &'static str, path: String) -> Reject {
    Reject::new(module, "field_invalid").with_detail(path)
}

struct Code;

impl CardModule for Code {
    fn name(&self) -> &'static str {
        CODE_KEY
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&CODE)
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let code = ctx.card.code();
        // Only a new card gets a code. Its request names it at the top level, so that is
        // where a bad one is.
        let fits = match ctx.op {
            Operation::Create => valid_code(code),
            _ => code == ctx.stored.code(),
        };
        if fits {
            Ok(())
        } else {
            Err(invalid(CODE_KEY, "/code".into()))
        }
    }
}

struct Plan;

impl CardModule for Plan {
    fn name(&self) -> &'static str {
        "plan"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&PLAN)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["plan.lane", "plan.phase"]
    }
    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        match op {
            Operation::Create | Operation::Content => vec![ReadSpec::PlanSettings],
            _ => vec![],
        }
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let (Some(settings), Some(value)) = (ctx.plan, ctx.card.live("plan")) else {
            return Ok(());
        };
        let old = ctx.stored.live("plan");
        for (field, allowed) in [("lane", &settings.lanes), ("phase", &settings.phases)] {
            // A value the write leaves alone stays valid after the plan drops it.
            let unchanged = old.and_then(|o| o.get(field)) == value.get(field);
            if let Some(v) = value.get(field).and_then(Value::as_str)
                && !unchanged
                && !allowed.iter().any(|a| a == v)
            {
                return Err(invalid("plan", format!("/fields/plan/{field}")));
            }
        }
        Ok(())
    }
}

struct Type;

impl CardModule for Type {
    fn name(&self) -> &'static str {
        "type"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&TYPE)
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let name = ctx.new.type_name.as_deref();
        let unchanged = name.is_some() && name == ctx.old.type_name.as_deref();
        match name {
            Some(name) if unchanged || ctx.types.get(name).is_some() => Ok(()),
            _ => Err(invalid("type", "/fields/type/name".into())),
        }
    }
}

struct WorkflowModule;

impl CardModule for WorkflowModule {
    fn name(&self) -> &'static str {
        "workflow"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&WORKFLOW)
    }
    fn rules(&self) -> &'static [&'static str] {
        &[REQUIRE_FIELD, ADD_INBOX]
    }
    fn check_rule(
        &self,
        rule: &RuleDef,
        _: RulePlace<'_>,
        _: &Workflow,
    ) -> Result<(), SettingsIssue> {
        if rule.rule == ADD_INBOX {
            return inbox_item(rule).map(|_| ());
        }
        known_settings(&rule.settings, &[FIELD, THIS_WRITE])?;
        let field = match rule.settings.get(FIELD).and_then(Value::as_str) {
            Some(field) if can_require(field) => field,
            _ => return refused(FIELD, "expected a card field a write can fill in"),
        };
        match rule.settings.get(THIS_WRITE) {
            None | Some(Value::Bool(false)) => Ok(()),
            Some(Value::Bool(true)) if [PR_FIELD, NOTE_FIELD].contains(&field) => Ok(()),
            Some(Value::Bool(true)) => refused(THIS_WRITE, "a status write cannot send this field"),
            Some(_) => refused(THIS_WRITE, "expected true or false"),
        }
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        require_fields(ctx)
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        if !ctx.moves() || ctx.source == Source::Import {
            return Ok(vec![]);
        }
        let rules = ctx.rules.iter().filter(|r| r.rule == ADD_INBOX);
        // The settings were checked before any hook ran.
        Ok(rules.filter_map(|r| inbox_item(r).ok()).collect())
    }
}

/// The inbox item an `add_inbox` rule asks for: as a status write's own, its text is not
/// blank and no longer than a note.
fn inbox_item(rule: &RuleDef) -> Result<Effect, SettingsIssue> {
    known_settings(&rule.settings, &[KIND, TEXT])?;
    let setting = |key| rule.settings.get(key).and_then(Value::as_str);
    let kind = match setting(KIND) {
        Some("todo") => InboxKind::Todo,
        Some("ask") => InboxKind::Ask,
        _ => {
            return Err(SettingsIssue {
                key: KIND.into(),
                detail: "expected todo or ask".into(),
            });
        }
    };
    let fits = |t: &&str| !t.trim().is_empty() && t.chars().count() as u64 <= NOTE_MAX_LENGTH;
    match setting(TEXT).filter(fits) {
        Some(text) => Ok(Effect::AddInbox {
            kind,
            text: text.into(),
        }),
        None => Err(SettingsIssue {
            key: TEXT.into(),
            detail: format!("expected text of 1 to {NOTE_MAX_LENGTH} characters"),
        }),
    }
}

/// The `require_field` rules of a status write: all of them when it moves the card, and
/// those whose field it sends when the card stays.
fn require_fields(ctx: &WriteContext<'_>) -> Result<(), Reject> {
    if ctx.force || ctx.source == Source::Import {
        return Ok(());
    }
    for rule in ctx.rules.iter().filter(|r| r.rule == REQUIRE_FIELD) {
        let path = rule.settings.get(FIELD).and_then(Value::as_str);
        let path = path.unwrap_or_default();
        let sent = ctx.sent.contains(&path);
        if !ctx.moves() && !sent {
            continue;
        }
        let this_write = rule.settings.get(THIS_WRITE) == Some(&Value::Bool(true));
        let value = path
            .split_once('.')
            .and_then(|(schema, field)| ctx.card.live(schema)?.get(field));
        if !filled(value) || this_write && !sent {
            return Err(Reject::new("workflow", "field_required").with_detail(path));
        }
    }
    Ok(())
}

/// The fields the rules on a move of `card` to the state `to` ask for and it still lacks,
/// each once: those of `require_field` with no value, or that the write itself must send,
/// and the note a recorded decision takes. The owner's force skips only the former.
pub fn missing_fields(workflow: &Workflow, card: &Card, to: &str) -> Vec<String> {
    let value = |path: &str| {
        let (schema, field) = path.split_once('.')?;
        card.live(schema)?.get(field)
    };
    let from = value("workflow.state").and_then(Value::as_str);
    let from = from.unwrap_or_default();
    let state = workflow.state(to).into_iter().flat_map(|s| &s.rules);
    let step = workflow.transition(from, to).into_iter();
    let mut missing: Vec<String> = Vec::new();
    for rule in state.chain(step.flat_map(|t| &t.rules)) {
        let (path, this_write) = match rule.rule.as_str() {
            REQUIRE_FIELD => (
                rule.settings.get(FIELD).and_then(Value::as_str),
                rule.settings.get(THIS_WRITE) == Some(&Value::Bool(true)),
            ),
            // A card that is done already keeps its decision.
            RECORD_DECISION if workflow.class_of(from) != Some(StateClass::Done) => {
                (Some(NOTE_FIELD), false)
            }
            _ => continue,
        };
        let path = path.unwrap_or_default();
        if (this_write || !filled(value(path))) && !missing.iter().any(|m| m == path) {
            missing.push(path.to_owned());
        }
    }
    missing
}

struct Lifecycle;

impl CardModule for Lifecycle {
    fn name(&self) -> &'static str {
        "lifecycle"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&LIFECYCLE)
    }
    fn index_paths(&self) -> &'static [&'static str] {
        &["lifecycle.merged_into"]
    }
}

struct Audit;

impl CardModule for Audit {
    fn name(&self) -> &'static str {
        "audit"
    }
    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&AUDIT)
    }
}

struct Decision;

impl CardModule for Decision {
    fn name(&self) -> &'static str {
        "decision"
    }
    fn rules(&self) -> &'static [&'static str] {
        &[RECORD_DECISION]
    }
    fn check_rule(
        &self,
        rule: &RuleDef,
        place: RulePlace<'_>,
        workflow: &Workflow,
    ) -> Result<(), SettingsIssue> {
        known_settings(&rule.settings, &[])?;
        if !matches!(place, RulePlace::State(s) if s.class == StateClass::Done) {
            return refused("", "only a done state takes this rule");
        }
        // Else a card could finish without a decision, or keep one it never recorded.
        let mut done = workflow
            .states()
            .iter()
            .filter(|s| s.class == StateClass::Done);
        if !done.all(|s| s.rules.iter().any(|r| r.rule == RECORD_DECISION)) {
            return refused("", "every done state of the workflow needs this rule");
        }
        Ok(())
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        // The rule stands on every done state, so the class tells when it applies.
        if !ctx.workflow.has_state_rule(RECORD_DECISION) {
            return Ok(vec![]);
        }
        match (ctx.was_done(), ctx.is_done()) {
            (false, true) => {
                let note = ctx.new.note.as_deref().unwrap_or("");
                if note.trim().is_empty() {
                    return Err(Reject::new("decision", "decision_empty"));
                }
                Ok(vec![Effect::RecordDecision {
                    title: ctx.new.title.clone(),
                    body: note.to_owned(),
                }])
            }
            (true, false) => Ok(vec![Effect::ReopenDecisions]),
            (true, true) if ctx.old.note != ctx.new.note => {
                Err(Reject::new("decision", "decision_locked"))
            }
            _ => Ok(vec![]),
        }
    }
}
