//! The `cycle` plugin: `fields.cycle.key` names the cycle a card belongs to, a card group
//! of the dimension `cycle`. A write that sets another cycle needs one that is open to the
//! card's project and not closed; every other write leaves the card's cycle unchecked, so
//! the cards of a closed cycle still change and can leave it.

use cardplan_core::card::Card;
use cardplan_core::module::{
    CardModule, ModuleField, ModuleSchema, ModuleType, Operation, ReadSpec, Reject, WriteContext,
};
use cardplan_core::schema::{FieldType, ScalarType};

/// The plugin's name, its key in `fields`, and the dimension of its groups.
const NAME: &str = "cycle";
const KEY: &str = "key";

static SCHEMA: ModuleSchema = ModuleSchema {
    name: NAME,
    versioned: true,
    fields: &[ModuleField {
        name: KEY,
        ty: ModuleType::Plain(FieldType::Scalar(ScalarType::String)),
        nullable: true,
        server_managed: false,
        max_length: None,
    }],
};

/// The module to register.
#[derive(Debug, Clone, Copy, Default)]
pub struct Cycle;

impl CardModule for Cycle {
    fn name(&self) -> &'static str {
        NAME
    }

    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&SCHEMA)
    }

    fn index_paths(&self) -> &'static [&'static str] {
        &["cycle.key"]
    }

    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        match op {
            // These never write the card's own fields.
            Operation::Status | Operation::Links | Operation::Archive | Operation::Unarchive => {
                vec![]
            }
            Operation::Create
            | Operation::Content
            | Operation::ChangeType
            | Operation::Merge
            | Operation::Unmerge => vec![ReadSpec::Groups { dimension: NAME }],
        }
    }

    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let key = match key_of(ctx.card) {
            Some(key) if key_of(ctx.stored) != Some(key) => key,
            _ => return Ok(()),
        };
        let cycle = ctx
            .groups
            .unwrap_or_default()
            .iter()
            .find(|g| g.dimension == NAME && g.key == key);
        match cycle {
            None => Err(Reject::new(NAME, "cycle.unknown")
                .with_detail(format!("no cycle {key} is open to the card's project"))),
            Some(cycle) if cycle.closed => Err(Reject::new(NAME, "cycle.closed")
                .with_detail(format!("cycle {key} is closed and takes no more cards"))),
            Some(_) => Ok(()),
        }
    }
}

/// The key of the cycle `card` is in.
fn key_of(card: &Card) -> Option<&str> {
    card.live(NAME)?.get(KEY)?.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardplan_core::module::{
        Caller, Group, HookError, LinkGraph, PlanSettings, RefReads, Registry, Source, TypeConfig,
        Write, Writer,
    };
    use cardplan_core::workflow::Workflow;
    use serde_json::json;

    fn card(cycle: Option<&str>) -> Card {
        let mut card = Card::new(7, "C7", "Pick a store");
        for (name, value) in [
            ("plan", json!({"_v": 1, "project_id": 1, "plan_id": 1})),
            ("type", json!({"_v": 1, "name": "code"})),
            ("workflow", json!({"_v": 1, "state": "todo"})),
            ("lifecycle", json!({"_v": 1})),
        ] {
            card.fields.insert(name.into(), value);
        }
        if let Some(key) = cycle {
            card.fields
                .insert(NAME.into(), json!({"_v": 1, "key": key}));
        }
        card
    }

    fn group(dimension: &str, key: &str, closed: bool) -> Group {
        Group {
            dimension: dimension.into(),
            key: key.into(),
            closed,
        }
    }

    /// The code `op` is refused with, moving a card from the cycle `old` to `new`.
    fn refused(op: Operation, old: Option<&str>, new: Option<&str>) -> Option<&'static str> {
        let groups = [
            group("area", "ui", false),
            group("area", "open", true),
            group(NAME, "open", false),
            group(NAME, "shut", true),
        ];
        let types =
            TypeConfig::parse(&json!({"types": {"code": {"modules": [NAME]}}}), &[]).unwrap();
        let write = Write {
            op,
            source: Source::Normal,
            force: false,
            sent: &[],
            stored: &card(old),
            writer: Writer {
                caller: Caller::Owner,
                actor: "owner",
                now: "2026-12-22T08:00:00.000Z",
                write_id: "w1",
            },
            workflow: &Workflow::deferrable(),
            stored_workflow: &Workflow::deferrable(),
            types: &types,
            data: &[],
            plan: Some(&PlanSettings::default()),
            decisions: None,
            groups: Some(&groups),
            links: Some(&LinkGraph::default()),
            refs: &RefReads::default(),
        };
        let registry = Registry::new(vec![Box::new(Cycle)], &[]).unwrap();
        match registry.run(&write, card(new), || Ok(())) {
            Ok(_) => None,
            Err(HookError::Reject(r)) => Some(r.code),
            Err(other) => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_a_changed_cycle_is_checked() {
        let edit = |old, new| refused(Operation::Content, old, new);
        assert_eq!(edit(None, Some("open")), None);
        assert_eq!(edit(None, Some("shut")), Some("cycle.closed"));
        assert_eq!(edit(None, Some("ui")), Some("cycle.unknown"));
        assert_eq!(edit(Some("open"), Some("shut")), Some("cycle.closed"));
        assert_eq!(edit(Some("shut"), Some("shut")), None);
        assert_eq!(edit(Some("gone"), Some("gone")), None);
        assert_eq!(edit(Some("shut"), None), None);
        assert_eq!(edit(Some("shut"), Some("open")), None);
    }

    #[test]
    fn every_write_of_the_cards_fields_is_checked() {
        for op in [
            Operation::Create,
            Operation::Content,
            Operation::ChangeType,
            Operation::Merge,
            Operation::Unmerge,
        ] {
            assert_eq!(Cycle.reads(op), [ReadSpec::Groups { dimension: NAME }]);
            assert_eq!(
                refused(op, None, Some("shut")),
                Some("cycle.closed"),
                "{op:?}"
            );
        }
        // A status change reads no groups.
        assert_eq!(Cycle.reads(Operation::Status), []);
    }
}
