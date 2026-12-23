use serde_json::Value;

use super::schema::same_fields;
use super::{
    CardHead, CardModule, Effect, IndexRow, NOTE_MAX_LENGTH, Operation, RECORD_DECISION, ReadSpec,
    Registry, Reject, Source, Write, WriteContext, valid_name, value_rows,
};
use crate::card::Card;
use crate::error::Error;
use crate::schema::DataSchema;
use crate::workflow::RuleDef;

/// The outcome of the hooks: the card to commit, the effects the store
/// applies besides the card, and the card's index rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Decided {
    pub card: Card,
    /// Decisions and inbox items; own-field changes are already in `card`.
    pub effects: Vec<Effect>,
    pub index_rows: Vec<IndexRow>,
}

/// Why the hooks did not produce a card.
#[derive(Debug, Clone, PartialEq)]
pub enum HookError {
    /// A module or the gates refused the write.
    Reject(Reject),
    /// A data schema refused the final card.
    Invalid(Error),
    /// A module broke the module rules: an implementation error (500).
    Bug(String),
}

/// Fields `on_change` may not touch, because the checks already ran on them.
const CHECKED: &[(&str, &[&str])] = &[
    (
        "workflow",
        &["state", "note", "pr", "claim_hash", "claimed_at"],
    ),
    ("type", &["name"]),
    ("plan", &["project_id", "plan_id"]),
    ("links", &["items"]),
    ("lifecycle", &["archived_at", "merged_into"]),
];

impl From<Reject> for HookError {
    fn from(reject: Reject) -> HookError {
        HookError::Reject(reject)
    }
}

impl Registry {
    /// Runs the module hooks for one write, after the fixed core checks:
    /// each module's `check`, then `gates` (readiness and gates), then each
    /// module's `on_change`, then their own-field changes on `draft`, then
    /// `validate` by every module and data schema on the final draft, then
    /// the index rows. The first refusal in that order wins. A plugin takes part when
    /// the card's type lists it, or where its workflow rule applies to the write; one
    /// that guards every type also checks and validates the other cards.
    pub fn run(
        &self,
        write: &Write<'_>,
        mut draft: Card,
        gates: impl FnOnce() -> Result<(), Reject>,
    ) -> Result<Decided, HookError> {
        let (old, new) = (CardHead::of(write.stored), CardHead::of(&draft));
        for spec in self.reads(write.op) {
            let present = match spec {
                ReadSpec::PlanSettings => write.plan.is_some(),
                ReadSpec::PlanDecisions => write.decisions.is_some(),
                ReadSpec::Groups { .. } => write.groups.is_some(),
                ReadSpec::LinkTargets | ReadSpec::LinkReachable | ReadSpec::LinkSources => {
                    write.links.is_some()
                }
                ReadSpec::AncestorsByPath { path } => write.refs.ancestors(path).is_some(),
                ReadSpec::ReferrersByPath { path } => write.refs.referrers(path).is_some(),
            };
            if !present {
                return Err(HookError::Bug(format!(
                    "the write lacks the {spec:?} read a module asked for"
                )));
            }
        }
        // A stored rule that is misplaced, malformed or of a plugin that is gone must not
        // be skipped in silence, so a workflow that has one takes no status write.
        if write.op == Operation::Status
            && let Err(issues) = self.check_rules(write.workflow)
        {
            return Err(HookError::Bug(format!(
                "workflow {} has bad rules: {issues:?}",
                write.workflow.name()
            )));
        }
        let def = new.type_name.as_deref().and_then(|t| write.types.get(t));
        let provided = def.map(|d| self.role_schemas(d)).unwrap_or_default();
        let roles: Vec<&DataSchema> = write.data.iter().copied().chain(&provided).collect();
        let before = draft.clone();
        let candidate = context(write, &before, &old, &new, &roles);
        let used =
            |m: &dyn CardModule| self.plugin(m.name()).is_none() || candidate.lists(m.name());
        let rules = rules_for(write, &old, &new);
        let checking: Vec<(&dyn CardModule, Vec<&RuleDef>)> = self
            .modules()
            .map(|m| {
                let own = |r: &&RuleDef| m.rules().contains(&r.rule.as_str());
                let own: Vec<&RuleDef> = rules.iter().copied().filter(own).collect();
                (m, own)
            })
            // A workflow's rule holds whatever the card's type lists.
            .filter(|(m, rules)| used(*m) || m.every_type() || !rules.is_empty())
            .collect();

        for (module, rules) in &checking {
            let ctx = WriteContext { rules, ..candidate };
            module.check(&ctx).map_err(|r| self.refused(*module, r))?;
        }
        gates()?;

        let records = write.workflow.has_state_rule(RECORD_DECISION);
        let mut asked = Vec::new();
        for (module, rules) in &checking {
            let used = used(*module);
            if !used && rules.is_empty() {
                continue;
            }
            let ctx = WriteContext { rules, ..candidate };
            let effects = module
                .on_change(&ctx)
                .map_err(|r| self.refused(*module, r))?;
            for effect in effects {
                if !used && matches!(effect, Effect::SetOwnFields(_)) {
                    return Err(HookError::Bug(format!(
                        "{} set its fields on a card whose type does not list it",
                        module.name()
                    )));
                }
                let decides = records && module.rules().contains(&RECORD_DECISION);
                asked.push((*module, decides, effect));
            }
        }
        let effects = apply(&candidate, &mut draft, asked)?;
        for (schema, fields) in CHECKED {
            if !same_fields(
                before.fields.get(*schema),
                draft.fields.get(*schema),
                fields,
            ) {
                return Err(HookError::Bug(format!(
                    "on_change changed checked fields of {schema}"
                )));
            }
        }

        // The head holds only the title and checked fields, so `new` still fits the draft.
        let last = context(write, &draft, &old, &new, &roles);
        for (module, rules) in &checking {
            let ctx = WriteContext { rules, ..last };
            module
                .validate(&ctx)
                .map_err(|r| self.refused(*module, r))?;
        }
        // Archiving leaves the data alone: a value an old schema let in does not stop it.
        let keeps_data = matches!(write.op, Operation::Archive | Operation::Unarchive);
        for schema in write.data.iter().filter(|_| !keeps_data) {
            let path = format!("/fields/{}", schema.name);
            schema
                .validate_value(draft.live(&schema.name), &path)
                .map_err(HookError::Invalid)?;
        }

        let mut index_rows = Vec::new();
        for module in self.modules().filter(|m| used(*m)) {
            let Some(value) = module.schema().and_then(|s| draft.live(s.name)) else {
                continue;
            };
            for row in module.index_rows(value) {
                if !module.index_paths().contains(&row.path.as_str()) {
                    return Err(HookError::Bug(format!(
                        "{} wrote undeclared index path {}",
                        module.name(),
                        row.path
                    )));
                }
                index_rows.push(row);
            }
        }
        for schema in write.data {
            index_rows.extend(data_rows(schema, draft.live(&schema.name)));
        }
        Ok(Decided {
            card: draft,
            effects,
            index_rows,
        })
    }

    /// A module's refusal of the write. A plugin's code is `<plugin>.<name>`, so that no
    /// one takes it for the core's or another plugin's.
    fn refused(&self, module: &dyn CardModule, reject: Reject) -> HookError {
        let name = module.name();
        let own = |code: &str| {
            let code = code.strip_prefix(name).and_then(|c| c.strip_prefix('.'));
            code.is_some_and(valid_name)
        };
        if self.plugin(name).is_some() && !own(reject.code) {
            let code = reject.code;
            return HookError::Bug(format!("{name} refused with the code {code}, not {name}.*"));
        }
        HookError::Reject(reject)
    }
}

/// The workflow rules a write must meet, whichever module provides them: see
/// [`WriteContext::rules`].
fn rules_for<'a>(write: &Write<'a>, old: &CardHead, new: &CardHead) -> Vec<&'a RuleDef> {
    let (Operation::Status, Some(to)) = (write.op, new.state.as_deref()) else {
        return vec![];
    };
    let workflow = write.workflow;
    let state = workflow.state(to).map(|s| &s.rules);
    let taken = (old.state.as_deref())
        .filter(|_| write.source == Source::Normal)
        .and_then(|from| workflow.transition(from, to))
        .map(|t| &t.rules);
    state.into_iter().chain(taken).flatten().collect()
}

/// The context of `write` for `card`, before any module's rules are set.
fn context<'a>(
    write: &Write<'a>,
    card: &'a Card,
    old: &'a CardHead,
    new: &'a CardHead,
    roles: &'a [&'a DataSchema],
) -> WriteContext<'a> {
    WriteContext {
        op: write.op,
        source: write.source,
        force: write.force,
        sent: write.sent,
        stored: write.stored,
        card,
        old,
        new,
        rules: &[],
        writer: write.writer,
        workflow: write.workflow,
        stored_workflow: write.stored_workflow,
        types: write.types,
        data: write.data,
        roles,
        plan: write.plan,
        decisions: write.decisions,
        groups: write.groups,
        links: write.links,
        refs: write.refs,
    }
}

/// Applies own-field changes to `draft` and returns the other effects,
/// refusing any a module has no right to.
fn apply(
    ctx: &WriteContext<'_>,
    draft: &mut Card,
    asked: Vec<(&dyn CardModule, bool, Effect)>,
) -> Result<Vec<Effect>, HookError> {
    let (was_done, is_done) = (ctx.was_done(), ctx.is_done());
    let mut decided = false;
    let mut out = Vec::new();
    for (module, decides, effect) in asked {
        let name = module.name();
        match &effect {
            Effect::SetOwnFields(value) => {
                let schema = module
                    .schema()
                    .filter(|s| s.name == name)
                    .ok_or_else(|| HookError::Bug(format!("{name} has no fields to set")))?;
                schema
                    .write(draft, value, true)
                    .map_err(|e| HookError::Bug(format!("{name} set invalid fields: {e}")))?;
                continue;
            }
            Effect::RecordDecision { .. } | Effect::ReopenDecisions => {
                let fits = match effect {
                    Effect::RecordDecision { .. } => !was_done && is_done,
                    _ => was_done && !is_done,
                };
                if !decides || !fits || decided {
                    return Err(HookError::Bug(format!(
                        "{name} returned a decision it may not"
                    )));
                }
                decided = true;
            }
            Effect::AddInbox { text, .. } => {
                let long = text.chars().count() as u64 > NOTE_MAX_LENGTH;
                if long || text.trim().is_empty() {
                    return Err(HookError::Bug(format!(
                        "{name} added an inbox item that is empty or longer than {NOTE_MAX_LENGTH} characters"
                    )));
                }
            }
        }
        out.push(effect);
    }
    Ok(out)
}

/// Rows for the fields a data schema marks `x-indexed`: one per value.
fn data_rows(schema: &DataSchema, value: Option<&Value>) -> Vec<IndexRow> {
    schema
        .fields
        .iter()
        .filter(|(_, f)| f.indexed)
        .filter_map(|(name, _)| Some((name, value?.get(name)?)))
        .flat_map(|(name, v)| value_rows(&format!("{}.{name}", schema.name), v))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::module::schema::{LIFECYCLE, PLAN, TYPE, WORKFLOW};
    use crate::module::{Caller, ModuleSchema, RefReads, TypeConfig, Writer};
    use crate::workflow::Workflow;

    /// A module in a built-in's place that sets fields in `on_change`.
    struct Setter(&'static str, &'static ModuleSchema, Value);

    impl CardModule for Setter {
        fn name(&self) -> &'static str {
            self.0
        }
        fn schema(&self) -> Option<&ModuleSchema> {
            Some(self.1)
        }
        fn on_change(&self, _: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
            Ok(vec![Effect::SetOwnFields(self.2.clone())])
        }
    }

    static NO_REFS: RefReads = RefReads {
        ancestors: vec![],
        referrers: vec![],
    };

    fn write<'a>(
        op: Operation,
        stored: &'a Card,
        workflow: &'a Workflow,
        types: &'a TypeConfig,
    ) -> Write<'a> {
        Write {
            op,
            source: Source::Normal,
            force: false,
            sent: &[],
            stored,
            writer: Writer {
                caller: Caller::Owner,
                actor: "owner",
                now: "2026-12-01T00:00:00.000Z",
                write_id: "w1",
            },
            workflow,
            stored_workflow: workflow,
            types,
            data: &[],
            plan: None,
            decisions: None,
            groups: None,
            links: None,
            refs: &NO_REFS,
        }
    }

    fn run(module: Setter) -> Result<Decided, HookError> {
        let registry = Registry::from_modules(vec![Box::new(module)]);
        let mut card = Card::new(1, "C1", "t");
        card.fields
            .insert("workflow".into(), json!({"_v": 1, "state": "todo"}));
        card.fields.insert(
            "plan".into(),
            json!({"_v": 1, "project_id": 1, "plan_id": 1}),
        );
        let workflow = Workflow::deferrable();
        let types = TypeConfig::default();
        let write = write(Operation::Content, &card, &workflow, &types);
        registry.run(&write, card.clone(), || Ok(()))
    }

    #[test]
    fn on_change_cannot_touch_checked_fields() {
        for value in [
            json!({"note": "x"}),
            json!({"state": "doing"}),
            json!({"claim_hash": "h"}),
        ] {
            assert!(matches!(
                run(Setter("workflow", &WORKFLOW, value)),
                Err(HookError::Bug(_))
            ));
        }
        for (name, schema, value) in [
            ("plan", &PLAN, json!({"plan_id": 2})),
            ("type", &TYPE, json!({"name": "other"})),
            ("lifecycle", &LIFECYCLE, json!({"merged_into": 3})),
        ] {
            assert!(matches!(
                run(Setter(name, schema, value)),
                Err(HookError::Bug(_))
            ));
        }
    }

    #[test]
    fn on_change_may_set_unchecked_own_fields() {
        let decided = run(Setter("plan", &PLAN, json!({"order": 2.5}))).unwrap();
        assert_eq!(decided.card.fields["plan"]["order"], json!(2.5));
        assert_eq!(decided.card.fields["plan"]["_v"], json!(2));
    }

    /// A module in the decision module's place that returns `effects`.
    struct Decider(Vec<Effect>, bool);

    impl CardModule for Decider {
        fn name(&self) -> &'static str {
            "decision"
        }
        fn rules(&self) -> &'static [&'static str] {
            if self.1 { &[RECORD_DECISION] } else { &[] }
        }
        fn on_change(&self, _: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
            Ok(self.0.clone())
        }
    }

    fn decide(effects: Vec<Effect>, from: &str, to: &str) -> Result<Decided, HookError> {
        decide_as(
            Decider(effects, true),
            &Workflow::deferrable_decide(),
            from,
            to,
        )
    }

    fn decide_as(
        module: Decider,
        workflow: &Workflow,
        from: &str,
        to: &str,
    ) -> Result<Decided, HookError> {
        let registry = Registry::from_modules(vec![Box::new(module)]);
        let card = |state: &str| {
            let mut card = Card::new(1, "C1", "t");
            card.fields.insert(
                "workflow".into(),
                json!({"_v": 1, "state": state, "note": "n"}),
            );
            card
        };
        let stored = card(from);
        let types = TypeConfig::default();
        let write = write(Operation::Status, &stored, workflow, &types);
        registry.run(&write, card(to), || Ok(()))
    }

    #[test]
    fn decision_effects_must_fit_the_transition_and_come_once() {
        let record = Effect::RecordDecision {
            title: "t".into(),
            body: "b".into(),
        };
        assert!(decide(vec![record.clone()], "review", "done").is_ok());
        assert!(decide(vec![Effect::ReopenDecisions], "done", "review").is_ok());
        // Only the module that provides the rule, and only in a workflow with it.
        for (provides, workflow) in [
            (false, Workflow::deferrable_decide()),
            (true, Workflow::deferrable()),
        ] {
            let module = Decider(vec![record.clone()], provides);
            assert!(matches!(
                decide_as(module, &workflow, "review", "done"),
                Err(HookError::Bug(_))
            ));
        }
        for (effects, from, to) in [
            (vec![record.clone()], "done", "done"),
            (vec![record.clone()], "done", "review"),
            (vec![Effect::ReopenDecisions], "review", "done"),
            (vec![record.clone(), record.clone()], "review", "done"),
            (vec![record, Effect::ReopenDecisions], "review", "done"),
        ] {
            assert!(matches!(decide(effects, from, to), Err(HookError::Bug(_))));
        }
    }
}
