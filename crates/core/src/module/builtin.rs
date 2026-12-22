use serde_json::{Map, Value};

use super::links::Links;
use super::schema::{AUDIT, LIFECYCLE, PLAN, TYPE, WORKFLOW};
use super::{
    CardHead, CardModule, DECISION_ON_DONE, Effect, IndexRow, ModuleSchema, Operation,
    PR_ON_REVIEW, RECORD_DECISION, REQUIRE_FIELD, ReadSpec, Reject, RulePlace, SettingsIssue,
    Source, WriteContext, builtin_schema, known_settings, valid_name,
};
use crate::schema::RESERVED_NAMES;
use crate::workflow::{RuleDef, StateClass, Workflow};

/// The built-in modules in hook order.
pub(super) fn modules() -> Vec<Box<dyn CardModule>> {
    vec![
        Box::new(Plan),
        Box::new(Type),
        Box::new(WorkflowModule),
        Box::new(Lifecycle),
        Box::new(Links),
        Box::new(Audit),
        Box::new(Decision),
    ]
}

/// The setting of `pr_on_review` that says from which stage on a card must have a PR, and
/// its values: from the review states on (when it is not set), or only when done. Stages,
/// not state names, so the check finds its states in every workflow.
const PR_STAGE: &str = "stage";
const FROM_REVIEW: &str = "review";
const FROM_DONE: &str = "done";

/// The settings of `require_field`.
const FIELD: &str = "field";
const THIS_WRITE: &str = "this_write";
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

fn rows(value: &Value, schema: &str, fields: &[&str]) -> Vec<IndexRow> {
    fields
        .iter()
        .filter_map(|f| {
            let v = value.get(*f).filter(|v| !v.is_null())?;
            Some(IndexRow {
                path: format!("{schema}.{f}"),
                value: v.clone(),
            })
        })
        .collect()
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
    fn index_rows(&self, value: &Value) -> Vec<IndexRow> {
        rows(value, "plan", &["lane", "phase"])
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
    fn behaviours(&self) -> &'static [&'static str] {
        &[PR_ON_REVIEW]
    }
    fn check_settings(
        &self,
        _behaviour: &str,
        settings: &Map<String, Value>,
    ) -> Result<(), SettingsIssue> {
        known_settings(settings, &[PR_STAGE])?;
        match settings.get(PR_STAGE).map(Value::as_str) {
            None | Some(Some(FROM_REVIEW | FROM_DONE)) => Ok(()),
            _ => Err(SettingsIssue {
                key: PR_STAGE.into(),
                detail: "expected review or done".into(),
            }),
        }
    }
    fn rules(&self) -> &'static [&'static str] {
        &[REQUIRE_FIELD]
    }
    fn check_rule(
        &self,
        rule: &RuleDef,
        _: RulePlace<'_>,
        _: &Workflow,
    ) -> Result<(), SettingsIssue> {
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
        require_fields(ctx)?;
        let Some(on) = ctx.behaviour(PR_ON_REVIEW) else {
            return Ok(());
        };
        let from_done = on.settings.get(PR_STAGE).and_then(Value::as_str) == Some(FROM_DONE);
        let needs_pr = |state: &str| {
            ctx.workflow.class_of(state) == Some(StateClass::Done)
                || !from_done && ctx.workflow.in_review(state)
        };
        let applies = ctx.op == Operation::Status
            && ctx.source == Source::Normal
            && !ctx.force
            && (ctx.moves() || ctx.sent.contains(&PR_FIELD));
        if applies && ctx.new.pr.is_none() && ctx.new.state.as_deref().is_some_and(needs_pr) {
            return Err(Reject::new("workflow", "pr_required"));
        }
        Ok(())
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
    fn index_rows(&self, value: &Value) -> Vec<IndexRow> {
        rows(value, "lifecycle", &["merged_into"])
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
    fn behaviours(&self) -> &'static [&'static str] {
        &[DECISION_ON_DONE]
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
        let by_rule = ctx.workflow.has_state_rule(RECORD_DECISION);
        if !by_rule && ctx.behaviour(DECISION_ON_DONE).is_none() {
            return Ok(vec![]);
        }
        let done = |head: &CardHead| {
            head.state.as_deref().and_then(|s| ctx.workflow.class_of(s)) == Some(StateClass::Done)
        };
        match (done(ctx.old), done(ctx.new)) {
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
