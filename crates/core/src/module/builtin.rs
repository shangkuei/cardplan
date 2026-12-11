use serde_json::Value;

use super::schema::{AUDIT, LIFECYCLE, PLAN, TYPE, WORKFLOW};
use super::{
    CardChange, CardHead, CardModule, DECISION_ON_DONE, Effect, IndexRow, ModuleSchema, Operation,
    PR_ON_REVIEW, ReadSpec, Reject, Snapshot, Source,
};
use crate::card::Card;
use crate::workflow::StateClass;

/// The built-in modules in hook order; `links` will take its slot after
/// `lifecycle`.
pub(super) fn modules() -> Vec<Box<dyn CardModule>> {
    vec![
        Box::new(Plan),
        Box::new(Type),
        Box::new(WorkflowModule),
        Box::new(Lifecycle),
        Box::new(Audit),
        Box::new(Decision),
    ]
}

/// The state a card must have a PR in when the type turns on `pr_on_review`.
const REVIEW_STATE: &str = "review";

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
    fn reads(&self, op: Operation, _card: &CardHead) -> Vec<ReadSpec> {
        match op {
            Operation::Create | Operation::Content => vec![ReadSpec::PlanSettings],
            _ => vec![],
        }
    }
    fn validate(&self, snap: &Snapshot<'_>, card: &Card) -> Result<(), Reject> {
        let (Some(settings), Some(value)) = (snap.plan, card.live("plan")) else {
            return Ok(());
        };
        let old = snap.card.live("plan");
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
    fn validate(&self, snap: &Snapshot<'_>, card: &Card) -> Result<(), Reject> {
        let name = CardHead::of(card).type_name;
        let unchanged = name.is_some() && name == CardHead::of(snap.card).type_name;
        match name {
            Some(name) if unchanged || snap.types.get(&name).is_some() => Ok(()),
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
    fn check(
        &self,
        _snap: &Snapshot<'_>,
        change: &CardChange,
        active: &[&str],
    ) -> Result<(), Reject> {
        let applies = active.contains(&PR_ON_REVIEW)
            && change.op == Operation::Status
            && change.source == Source::Normal
            && !change.force
            && (change.new.state != change.old.state || change.pr_in_request);
        if applies && change.new.state.as_deref() == Some(REVIEW_STATE) && change.new.pr.is_none() {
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
    fn reads(&self, op: Operation, _card: &CardHead) -> Vec<ReadSpec> {
        // Any write that can move a card in or out of the done class.
        match op {
            Operation::Content | Operation::Links => vec![],
            _ => vec![ReadSpec::PlanDecisions],
        }
    }
    fn on_change(
        &self,
        snap: &Snapshot<'_>,
        change: &CardChange,
        active: &[&str],
    ) -> Result<Vec<Effect>, Reject> {
        if !active.contains(&DECISION_ON_DONE) {
            return Ok(vec![]);
        }
        let done = |head: &CardHead| {
            head.state
                .as_deref()
                .and_then(|s| snap.workflow.class_of(s))
                == Some(StateClass::Done)
        };
        match (done(&change.old), done(&change.new)) {
            (false, true) => {
                let note = change.new.note.as_deref().unwrap_or("");
                if note.trim().is_empty() {
                    return Err(Reject::new("decision", "decision_empty"));
                }
                Ok(vec![Effect::RecordDecision {
                    title: snap.card.title.clone(),
                    body: note.to_owned(),
                }])
            }
            (true, false) => Ok(vec![Effect::ReopenDecisions]),
            (true, true) if change.old.note != change.new.note => {
                Err(Reject::new("decision", "decision_locked"))
            }
            _ => Ok(vec![]),
        }
    }
}
