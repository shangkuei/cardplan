use super::{LinkedCard, ReadSpec};
use crate::workflow::StateClass;

/// A card around the written one, as a reference check sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCard {
    pub id: i64,
    pub state: String,
    /// The class of `state` in the card's own workflow; `None` when that workflow has no
    /// such state, so a badly stored card does not stop the writes around it.
    pub class: Option<StateClass>,
    pub archived: bool,
    pub merged: bool,
}

impl RefCard {
    /// The card as a refusal names it.
    pub fn named(&self) -> LinkedCard {
        LinkedCard {
            card: self.id,
            state: self.state.clone(),
            kind: None,
        }
    }
}

/// The cards the written card reaches by following one card reference field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestors {
    /// The field, as in [`ReadSpec::AncestorsByPath`].
    pub path: String,
    /// The card the write leaves in the field, then the card that one names, and so on.
    /// Stops before a card it already holds. The written card itself may be in it, to tell
    /// a loop: read its state and marks from the write context, not here.
    /// A reference that a module changes in `on_change` is not followed.
    pub cards: Vec<RefCard>,
}

impl Ancestors {
    /// The way from card `id` through its reference back to itself, starting and ending
    /// at `id`; `None` when the references do not come back to it.
    pub fn cycle(&self, id: i64) -> Option<Vec<i64>> {
        let end = self.cards.iter().position(|c| c.id == id)?;
        let round = self.cards[..=end].iter().map(|c| c.id);
        Some(std::iter::once(id).chain(round).collect())
    }
}

/// The cards that name the written card in one card reference field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Referrers {
    /// The field, as in [`ReadSpec::ReferrersByPath`].
    pub path: String,
    /// By id, without the archived and merged ones and the written card itself.
    pub cards: Vec<RefCard>,
}

/// The card reference reads of a write, one entry for each read a module asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefReads {
    pub ancestors: Vec<Ancestors>,
    pub referrers: Vec<Referrers>,
}

impl RefReads {
    /// The answer to [`ReadSpec::AncestorsByPath`] for `path`.
    pub fn ancestors(&self, path: &str) -> Option<&Ancestors> {
        self.ancestors.iter().find(|a| a.path == path)
    }

    /// The answer to [`ReadSpec::ReferrersByPath`] for `path`.
    pub fn referrers(&self, path: &str) -> Option<&Referrers> {
        self.referrers.iter().find(|r| r.path == path)
    }

    /// The answers to the reference reads in `specs` for a card that names no card and
    /// that no card names.
    pub fn none(specs: &[ReadSpec]) -> RefReads {
        let mut out = RefReads::default();
        for spec in specs {
            match spec {
                ReadSpec::AncestorsByPath { path } => out.ancestors.push(Ancestors {
                    path: (*path).to_owned(),
                    cards: vec![],
                }),
                ReadSpec::ReferrersByPath { path } => out.referrers.push(Referrers {
                    path: (*path).to_owned(),
                    cards: vec![],
                }),
                _ => {}
            }
        }
        out
    }
}
