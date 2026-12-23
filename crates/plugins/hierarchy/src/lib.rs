//! The `hierarchy` plugin: `fields.hierarchy.parent` names the card a card belongs under,
//! any other card of the project. The parents make no loop, and a card with children in
//! sight that are not done can be neither archived nor merged. A parent is no dependency:
//! readiness, gates and counts do not look at it.

use cardplan_core::card::Card;
use cardplan_core::module::{
    CardModule, ModuleField, ModuleSchema, ModuleType, Operation, ReadSpec, RefCard, RefReads,
    Reject, WriteContext,
};
use cardplan_core::workflow::StateClass;
use serde_json::Value;

/// The plugin's name and its key in `fields`.
const NAME: &str = "hierarchy";
const PARENT: &str = "parent";
/// The parent's index path, followed up to the ancestors and back to the children.
const PATH: &str = "hierarchy.parent";

static SCHEMA: ModuleSchema = ModuleSchema {
    name: NAME,
    versioned: true,
    fields: &[ModuleField {
        name: PARENT,
        ty: ModuleType::CardRef,
        nullable: true,
        server_managed: false,
        max_length: None,
    }],
};

/// The module to register.
#[derive(Debug, Clone, Copy, Default)]
pub struct Hierarchy;

impl CardModule for Hierarchy {
    fn name(&self) -> &'static str {
        NAME
    }

    fn schema(&self) -> Option<&ModuleSchema> {
        Some(&SCHEMA)
    }

    /// A parent's type need not list the plugin.
    fn every_type(&self) -> bool {
        true
    }

    fn index_paths(&self) -> &'static [&'static str] {
        &[PATH]
    }

    fn reads(&self, op: Operation) -> Vec<ReadSpec> {
        let (up, down) = (
            ReadSpec::AncestorsByPath { path: PATH },
            ReadSpec::ReferrersByPath { path: PATH },
        );
        match op {
            Operation::Create
            | Operation::Status
            | Operation::Content
            | Operation::Unarchive
            | Operation::Unmerge => vec![up],
            Operation::Archive => vec![down],
            // A merge can set another parent in the same write, and change the type, which
            // names the operation then.
            Operation::Merge | Operation::ChangeType => vec![up, down],
            // Neither the parent nor what shows of the card changes.
            Operation::Links => vec![],
        }
    }

    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        let above = ctx.refs.ancestors(PATH);
        let parent = above.and_then(|a| a.cards.first());
        let set = parent.is_some_and(|p| parent_of(ctx) != Some(p.id));
        if set && let Some(path) = above.and_then(|a| a.cycle(ctx.card.id)) {
            return Err(Reject::new(NAME, "hierarchy.parent_cycle").with_path(path));
        }

        let (was, is) = (in_sight(ctx.stored), in_sight(ctx.card));
        let opens = is && !ctx.is_done() && (!was || ctx.was_done());
        if let Some(parent) = parent.filter(|p| (set || opens) && closed(p)) {
            return Err(Reject::new(NAME, "hierarchy.parent_closed")
                .with_cards(vec![parent.named()])
                .with_detail("the parent is archived or merged; bring it back, or name another"));
        }

        if was && !is {
            let below = ctx.refs.referrers(PATH);
            let open = below
                .iter()
                .flat_map(|r| &r.cards)
                .filter(|c| unfinished(c));
            let open: Vec<_> = open.map(RefCard::named).collect();
            if !open.is_empty() {
                return Err(Reject::new(NAME, "hierarchy.children_open")
                    .with_cards(open)
                    .with_detail("the card has children that are not done"));
            }
        }
        Ok(())
    }

    /// A card does not open again under a closed parent.
    fn stays_done(&self, refs: &RefReads) -> bool {
        let above = refs.ancestors(PATH);
        above.and_then(|a| a.cards.first()).is_some_and(closed)
    }
}

/// The parent the stored card has. One held by a card whose type did not list the plugin
/// does not count: a write that lists it sets the parent anew.
fn parent_of(ctx: &WriteContext<'_>) -> Option<i64> {
    let listed = ctx.old.type_name.as_deref().and_then(|t| ctx.types.get(t));
    listed.filter(|t| t.uses(NAME))?;
    ctx.stored.live(NAME)?.get(PARENT)?.as_i64()
}

/// A parent that takes no unfinished card.
fn closed(parent: &RefCard) -> bool {
    parent.archived || parent.merged
}

/// Neither archived nor merged.
fn in_sight(card: &Card) -> bool {
    let mark = |field| {
        let lifecycle = card.live("lifecycle");
        lifecycle.and_then(|l| l.get(field)).unwrap_or(&Value::Null)
    };
    mark("archived_at").is_null() && mark("merged_into").is_null()
}

/// Not done. A state its workflow does not have counts as not done.
fn unfinished(card: &RefCard) -> bool {
    card.class != Some(StateClass::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_write_reads_what_its_rules_look_at() {
        let up = ReadSpec::AncestorsByPath { path: PATH };
        let down = ReadSpec::ReferrersByPath { path: PATH };
        for (op, reads) in [
            (Operation::Create, vec![up]),
            (Operation::Status, vec![up]),
            (Operation::Content, vec![up]),
            (Operation::ChangeType, vec![up, down]),
            (Operation::Merge, vec![up, down]),
            (Operation::Unmerge, vec![up]),
            (Operation::Archive, vec![down]),
            (Operation::Unarchive, vec![up]),
            (Operation::Links, vec![]),
        ] {
            assert_eq!(Hierarchy.reads(op), reads, "{op:?}");
        }
    }
}
