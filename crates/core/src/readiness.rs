use std::fmt;

use crate::workflow::{Actor, Move, StateClass};

/// The parts of a card that decide its own readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardStatus {
    /// Class of the card's current state in its workflow.
    pub class: StateClass,
    /// Whether the card has been merged into another card.
    pub merged: bool,
}

/// The target of a start or finish link, as the card that links to it sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTarget {
    /// The target's card code.
    pub code: String,
    /// Class of the target's state in its own workflow.
    pub class: StateClass,
    /// Whether the target has been merged into another card.
    pub merged: bool,
}

impl LinkTarget {
    /// A target is closed when its state is in the done class or it has been merged.
    pub fn is_closed(&self) -> bool {
        self.class == StateClass::Done || self.merged
    }
}

/// Whether a card can be started. Always computed, never stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Done, or merged into another card.
    Closed,
    /// In the active class.
    Doing,
    /// In the parked class.
    Later,
    /// Not started; waits on these start dependencies, in link order.
    Wait(Vec<String>),
    /// Not started and every start dependency is closed.
    Ready,
}

impl Readiness {
    /// The API name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Doing => "doing",
            Self::Later => "later",
            Self::Wait(_) => "wait",
            Self::Ready => "ready",
        }
    }

    /// The codes this card waits on; empty unless [`Readiness::Wait`].
    pub fn waits_on(&self) -> &[String] {
        match self {
            Self::Wait(codes) => codes,
            _ => &[],
        }
    }
}

/// Computes a card's readiness from its status and its start-link targets.
///
/// Finish links are not an input: they never affect readiness, see [`check_gates`].
pub fn readiness(card: CardStatus, start: &[LinkTarget]) -> Readiness {
    if card.merged {
        return Readiness::Closed;
    }
    match card.class {
        StateClass::Done => Readiness::Closed,
        StateClass::Active => Readiness::Doing,
        StateClass::Parked => Readiness::Later,
        StateClass::Open => {
            let waiting = unclosed(start);
            if waiting.is_empty() {
                Readiness::Ready
            } else {
                Readiness::Wait(waiting)
            }
        }
    }
}

/// The finish-link targets that are not closed yet, in link order.
pub fn open_gates(finish: &[LinkTarget]) -> Vec<String> {
    unclosed(finish)
}

fn unclosed(targets: &[LinkTarget]) -> Vec<String> {
    targets
        .iter()
        .filter(|t| !t.is_closed())
        .map(|t| t.code.clone())
        .collect()
}

/// A move into the done class was refused because finish links are still open
/// (`gate_open`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateOpen {
    /// The open finish-link targets.
    pub cards: Vec<String>,
}

impl GateOpen {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        "gate_open"
    }
}

impl fmt::Display for GateOpen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.cards.join(", "))
    }
}

impl std::error::Error for GateOpen {}

/// Refuses a move into the done class while any finish link is open, unless gates are
/// ignored. Other moves, including in-place writes, are not affected.
pub fn check_gates(mv: Move, finish: &[LinkTarget], ignore_gates: bool) -> Result<(), GateOpen> {
    if ignore_gates || !mv.enters(StateClass::Done) {
        return Ok(());
    }
    let cards = open_gates(finish);
    if cards.is_empty() {
        Ok(())
    } else {
        Err(GateOpen { cards })
    }
}

/// A move into the active class was refused because the card is not ready (`not_ready`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotReady {
    /// The card's readiness at the time.
    pub readiness: Readiness,
}

impl NotReady {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        "not_ready"
    }
}

impl fmt::Display for NotReady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.readiness.as_str())
    }
}

impl std::error::Error for NotReady {}

/// Refuses a move into the active class unless the card is ready; only the owner's force
/// skips the check.
pub fn check_ready(mv: Move, readiness: &Readiness, actor: Actor) -> Result<(), NotReady> {
    if actor == Actor::OwnerForce
        || !mv.enters(StateClass::Active)
        || *readiness == Readiness::Ready
    {
        return Ok(());
    }
    Err(NotReady {
        readiness: readiness.clone(),
    })
}
