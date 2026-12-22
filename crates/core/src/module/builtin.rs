use serde_json::{Map, Value};

use super::links::Links;
use super::schema::{AUDIT, LIFECYCLE, PLAN, TYPE, WORKFLOW};
use super::{
    CardHead, CardModule, DECISION_ON_DONE, Effect, IndexRow, ModuleSchema, Operation,
    PR_ON_REVIEW, ReadSpec, Reject, SettingsIssue, Source, WriteContext, known_settings,
};
use crate::workflow::{StateClass, Workflow};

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

/// The setting of `pr_on_review` that names the state a card must have a PR in, and that
/// state when it is not set.
const PR_STATE: (&str, &str) = ("state", "review");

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
        known_settings(settings, &[PR_STATE.0])?;
        let Some(state) = settings.get(PR_STATE.0) else {
            return Ok(());
        };
        // One type may serve plans of different workflows, so a state of any
        // built-in one will do. A misspelt state would drop the check without a word.
        let known = |state: &str| {
            Workflow::builtins()
                .iter()
                .any(|w| w.class_of(state).is_some())
        };
        match state.as_str() {
            Some(state) if known(state) => Ok(()),
            _ => Err(SettingsIssue {
                key: PR_STATE.0.into(),
                detail: "expected a state of a built-in workflow".into(),
            }),
        }
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let Some(on) = ctx.behaviour(PR_ON_REVIEW) else {
            return Ok(());
        };
        let state = on.settings.get(PR_STATE.0).and_then(Value::as_str);
        let applies = ctx.op == Operation::Status
            && ctx.source == Source::Normal
            && !ctx.force
            && (ctx.new.state != ctx.old.state || ctx.pr_in_request);
        if applies
            && ctx.new.state.as_deref() == Some(state.unwrap_or(PR_STATE.1))
            && ctx.new.pr.is_none()
        {
            return Err(Reject::new("workflow", "pr_required"));
        }
        Ok(())
    }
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
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        if ctx.behaviour(DECISION_ON_DONE).is_none() {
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
