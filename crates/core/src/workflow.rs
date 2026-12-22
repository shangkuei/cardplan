use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde_json::{Map, Value};

use crate::module::{Caller, PR_FIELD, RECORD_DECISION, REQUIRE_FIELD};

/// The `from` of a transition that starts in any other state.
pub const ANY_STATE: &str = "*";

/// The class a workflow state belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StateClass {
    /// Not started.
    Open,
    /// In progress.
    Active,
    /// Finished; satisfies dependencies.
    Done,
    /// Set aside on purpose.
    Parked,
}

impl StateClass {
    /// The stored name of the class.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Active => "active",
            Self::Done => "done",
            Self::Parked => "parked",
        }
    }

    /// Parses a stored class name.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "open" => Some(Self::Open),
            "active" => Some(Self::Active),
            "done" => Some(Self::Done),
            "parked" => Some(Self::Parked),
            _ => None,
        }
    }
}

/// A rule on a state or a transition: a card module provides it by name and gives its
/// settings a meaning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleDef {
    /// The rule's name; a plugin's is `<plugin>.<name>`.
    pub rule: String,
    /// Its settings; empty when it has none.
    pub settings: Map<String, Value>,
}

impl RuleDef {
    /// Reads a rule as it is written: its name under `rule`, next to its settings.
    /// `None` when it is not an object or has no name.
    pub fn from_json(value: &Value) -> Option<RuleDef> {
        let mut settings = value.as_object()?.clone();
        match settings.remove("rule")? {
            Value::String(rule) => Some(RuleDef { rule, settings }),
            _ => None,
        }
    }
}

/// One state of a workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDef {
    /// Stable key, such as `todo`.
    pub key: String,
    /// UI label.
    pub label: String,
    /// The class of the state.
    pub class: StateClass,
    /// Whether the work is under review in this state. Only an active state may be one.
    pub review: bool,
    /// Rules for every status write that enters the state, whichever way it comes.
    pub rules: Vec<RuleDef>,
}

/// One allowed transition of a workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionDef {
    /// The state the card is in, or [`ANY_STATE`] for any state but `to`. A transition
    /// that names the state goes before one from any state.
    pub from: String,
    /// The state the card moves to.
    pub to: String,
    /// Who may take this transition. The owner with force may make any move.
    pub by: Vec<Caller>,
    /// Rules for the status writes that take this transition.
    pub rules: Vec<RuleDef>,
}

/// A workflow as data, before validation: states in display order, the initial state and
/// the allowed transitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowDef {
    /// Unique workflow name.
    pub name: String,
    /// States in display order.
    pub states: Vec<StateDef>,
    /// Key of the state a new card starts in.
    pub initial: String,
    /// Allowed transitions.
    pub transitions: Vec<TransitionDef>,
}

/// Why a [`WorkflowDef`] is not a valid workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowError {
    /// The name is empty.
    EmptyName,
    /// A state has an empty key.
    EmptyStateKey,
    /// A state has [`ANY_STATE`] as its key.
    ReservedStateKey,
    /// Two states share a key.
    DuplicateState(String),
    /// The initial state is not one of the states.
    UnknownInitial(String),
    /// The initial state is not in the open class.
    InitialNotOpen(String),
    /// A review state is not in the active class.
    ReviewNotActive(String),
    /// No state is in the done class.
    NoDoneState,
    /// A transition names a state that does not exist.
    UnknownTransitionState(String),
    /// A transition goes from a state to itself.
    SelfTransition(String),
    /// The same transition is listed twice.
    DuplicateTransition {
        /// Source state.
        from: String,
        /// Target state.
        to: String,
    },
    /// A transition that nobody may take.
    NobodyMayTake {
        /// Source state.
        from: String,
        /// Target state.
        to: String,
    },
    /// The same rule with the same settings is listed twice in one place.
    DuplicateRule(String),
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "workflow name is empty"),
            Self::EmptyStateKey => write!(f, "state key is empty"),
            Self::ReservedStateKey => write!(f, "state key {ANY_STATE:?} is reserved"),
            Self::DuplicateState(k) => write!(f, "duplicate state {k:?}"),
            Self::UnknownInitial(k) => write!(f, "initial state {k:?} is not a state"),
            Self::InitialNotOpen(k) => write!(f, "initial state {k:?} is not in the open class"),
            Self::ReviewNotActive(k) => write!(f, "review state {k:?} is not in the active class"),
            Self::NoDoneState => write!(f, "no state is in the done class"),
            Self::UnknownTransitionState(k) => write!(f, "transition names unknown state {k:?}"),
            Self::SelfTransition(k) => write!(f, "transition from {k:?} to itself"),
            Self::DuplicateTransition { from, to } => {
                write!(f, "duplicate transition {from:?} -> {to:?}")
            }
            Self::NobodyMayTake { from, to } => {
                write!(f, "nobody may take the transition {from:?} -> {to:?}")
            }
            Self::DuplicateRule(rule) => write!(f, "duplicate rule {rule:?}"),
        }
    }
}

impl std::error::Error for WorkflowError {}

/// Who asks for a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    /// A session token: only transitions a session may take.
    Session,
    /// The owner without force: only transitions the owner may take.
    Owner,
    /// The owner with `--force`: any move between states of the workflow.
    OwnerForce,
}

/// An accepted status write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// The target equals the current state: no transition, no class effects.
    InPlace,
    /// A move between two different states.
    Change {
        /// Class of the current state.
        from: StateClass,
        /// Class of the target state.
        to: StateClass,
    },
}

impl Move {
    /// Whether this move enters `class` from another class.
    pub fn enters(self, class: StateClass) -> bool {
        matches!(self, Self::Change { from, to } if from != class && to == class)
    }
}

/// Why a status write was refused by the workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionError {
    /// The state is not a state of this workflow (`field_invalid`).
    UnknownState(String),
    /// The workflow does not allow this transition for this actor (`bad_transition`).
    BadTransition {
        /// Current state.
        from: String,
        /// Requested state.
        to: String,
    },
}

impl TransitionError {
    /// The API error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownState(_) => "field_invalid",
            Self::BadTransition { .. } => "bad_transition",
        }
    }
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownState(k) => write!(f, "{}: unknown state {k:?}", self.code()),
            Self::BadTransition { from, to } => {
                write!(f, "{}: {from:?} -> {to:?}", self.code())
            }
        }
    }
}

impl std::error::Error for TransitionError {}

/// A validated workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workflow {
    def: WorkflowDef,
}

impl Workflow {
    /// Validates a workflow described as data.
    pub fn new(def: WorkflowDef) -> Result<Self, WorkflowError> {
        if def.name.is_empty() {
            return Err(WorkflowError::EmptyName);
        }
        let mut keys = HashSet::new();
        for s in &def.states {
            if s.key.is_empty() {
                return Err(WorkflowError::EmptyStateKey);
            }
            if s.key == ANY_STATE {
                return Err(WorkflowError::ReservedStateKey);
            }
            if !keys.insert(s.key.as_str()) {
                return Err(WorkflowError::DuplicateState(s.key.clone()));
            }
        }
        match def.states.iter().find(|s| s.key == def.initial) {
            None => return Err(WorkflowError::UnknownInitial(def.initial.clone())),
            Some(s) if s.class != StateClass::Open => {
                return Err(WorkflowError::InitialNotOpen(def.initial.clone()));
            }
            Some(_) => {}
        }
        if let Some(s) = (def.states.iter()).find(|s| s.review && s.class != StateClass::Active) {
            return Err(WorkflowError::ReviewNotActive(s.key.clone()));
        }
        if !def.states.iter().any(|s| s.class == StateClass::Done) {
            return Err(WorkflowError::NoDoneState);
        }
        let mut pairs = HashSet::new();
        for t in &def.transitions {
            for k in [&t.from, &t.to] {
                if !keys.contains(k.as_str()) && k != ANY_STATE {
                    return Err(WorkflowError::UnknownTransitionState(k.clone()));
                }
            }
            if t.to == ANY_STATE {
                return Err(WorkflowError::UnknownTransitionState(t.to.clone()));
            }
            if t.from == t.to {
                return Err(WorkflowError::SelfTransition(t.from.clone()));
            }
            if !pairs.insert((t.from.as_str(), t.to.as_str())) {
                return Err(WorkflowError::DuplicateTransition {
                    from: t.from.clone(),
                    to: t.to.clone(),
                });
            }
            if t.by.is_empty() {
                return Err(WorkflowError::NobodyMayTake {
                    from: t.from.clone(),
                    to: t.to.clone(),
                });
            }
        }
        let states = def.states.iter().map(|s| &s.rules);
        for rules in states.chain(def.transitions.iter().map(|t| &t.rules)) {
            for (i, rule) in rules.iter().enumerate() {
                if rules[..i].contains(rule) {
                    return Err(WorkflowError::DuplicateRule(rule.rule.clone()));
                }
            }
        }
        Ok(Self { def })
    }

    /// The built-in `merge` workflow, whose done state is `merged`.
    pub fn merge() -> Self {
        Self::new(builtin(
            "merge",
            &[
                ("todo", "還沒開", StateClass::Open),
                ("doing", "進行中", StateClass::Active),
                ("review", "審查中", StateClass::Active),
                ("merged", "已合併", StateClass::Done),
            ],
            &[
                ("todo", "doing"),
                ("doing", "review"),
                ("review", "doing"),
                ("review", "merged"),
            ],
        ))
        .expect("built-in workflow is valid")
    }

    /// The built-in `deferrable` workflow, whose done state is `done` and parked state `deferred`.
    pub fn deferrable() -> Self {
        Self::new(builtin(
            "deferrable",
            &[
                ("todo", "還沒開", StateClass::Open),
                ("doing", "進行中", StateClass::Active),
                ("review", "審查中", StateClass::Active),
                ("done", "完成", StateClass::Done),
                ("deferred", "延後", StateClass::Parked),
            ],
            &[
                ("todo", "doing"),
                ("doing", "review"),
                ("review", "doing"),
                ("review", "done"),
                ("todo", "deferred"),
                ("deferred", "todo"),
            ],
        ))
        .expect("built-in workflow is valid")
    }

    /// The built-in `merge-pr` workflow: `merge`, with a PR from the review state on.
    pub fn merge_pr() -> Self {
        Self::merge().with_rule("merge-pr", needs_pr, &require_pr())
    }

    /// The built-in `deferrable-pr` workflow: `deferrable`, with a PR from the review
    /// state on.
    pub fn deferrable_pr() -> Self {
        Self::deferrable().with_rule("deferrable-pr", needs_pr, &require_pr())
    }

    /// The built-in `deferrable-decide` workflow: `deferrable`, whose finished cards
    /// record their note as a decision.
    pub fn deferrable_decide() -> Self {
        let record = RuleDef {
            rule: RECORD_DECISION.to_owned(),
            settings: Map::new(),
        };
        let done = |s: &StateDef| s.class == StateClass::Done;
        Self::deferrable().with_rule("deferrable-decide", done, &record)
    }

    /// Every built-in workflow; the ones without rules come first.
    pub fn builtins() -> [Self; 5] {
        [
            Self::merge(),
            Self::deferrable(),
            Self::merge_pr(),
            Self::deferrable_pr(),
            Self::deferrable_decide(),
        ]
    }

    /// The built-in workflows a plan may use for all its cards: the ones without rules,
    /// since a rule belongs to some types of card only.
    pub fn for_plans() -> impl Iterator<Item = Self> {
        [Self::merge(), Self::deferrable()].into_iter()
    }

    /// This workflow named `name`, with `rule` on every state `on` picks.
    fn with_rule(self, name: &str, on: fn(&StateDef) -> bool, rule: &RuleDef) -> Self {
        let mut def = self.def;
        def.name = name.to_owned();
        for state in def.states.iter_mut().filter(|s| on(s)) {
            state.rules.push(rule.clone());
        }
        Self::new(def).expect("built-in workflow is valid")
    }

    /// The workflow as data, for seeding.
    pub fn to_def(&self) -> WorkflowDef {
        self.def.clone()
    }

    /// The workflow name.
    pub fn name(&self) -> &str {
        &self.def.name
    }

    /// States in display order.
    pub fn states(&self) -> &[StateDef] {
        &self.def.states
    }

    /// Allowed transitions.
    pub fn transitions(&self) -> &[TransitionDef] {
        &self.def.transitions
    }

    /// Key of the state a new card starts in.
    pub fn initial(&self) -> &str {
        &self.def.initial
    }

    /// Key of the first done-class state in display order.
    pub fn done_state(&self) -> &str {
        self.done_states()
            .next()
            .expect("a validated workflow has a done state")
    }

    /// Keys of every done-class state, in display order.
    pub fn done_states(&self) -> impl Iterator<Item = &str> {
        self.def
            .states
            .iter()
            .filter(|s| s.class == StateClass::Done)
            .map(|s| s.key.as_str())
    }

    /// The class of a state, or `None` if the key is not a state of this workflow.
    pub fn class_of(&self, key: &str) -> Option<StateClass> {
        self.state(key).map(|s| s.class)
    }

    /// The state `key`.
    pub fn state(&self, key: &str) -> Option<&StateDef> {
        self.def.states.iter().find(|s| s.key == key)
    }

    /// The transition a move from `from` to another state `to` takes: the one that names
    /// `from`, else the one from any state.
    pub fn transition(&self, from: &str, to: &str) -> Option<&TransitionDef> {
        let find = |key: &str| {
            let mut all = self.def.transitions.iter();
            all.find(|t| t.from == key && t.to == to)
        };
        if from == to {
            return None;
        }
        find(from).or_else(|| find(ANY_STATE))
    }

    /// Whether `caller` may move a card from `from` to another state `to` without force.
    pub fn allows(&self, from: &str, to: &str, caller: Caller) -> bool {
        self.transition(from, to)
            .is_some_and(|t| t.by.contains(&caller))
    }

    /// Whether a state of this workflow has the rule `name`.
    pub fn has_state_rule(&self, name: &str) -> bool {
        let mut rules = self.def.states.iter().flat_map(|s| &s.rules);
        rules.any(|r| r.rule == name)
    }

    /// Whether `key` is one of this workflow's review states.
    pub fn in_review(&self, key: &str) -> bool {
        self.def.states.iter().any(|s| s.key == key && s.review)
    }

    /// Checks a status write from `from` to `to` for `actor`.
    ///
    /// Both keys must be states of this workflow, even with force. Writing the current
    /// state is an in-place write and is not checked against the transitions.
    pub fn check_transition(
        &self,
        from: &str,
        to: &str,
        actor: Actor,
    ) -> Result<Move, TransitionError> {
        let from_class = self
            .class_of(from)
            .ok_or_else(|| TransitionError::UnknownState(from.to_owned()))?;
        let to_class = self
            .class_of(to)
            .ok_or_else(|| TransitionError::UnknownState(to.to_owned()))?;
        if from == to {
            return Ok(Move::InPlace);
        }
        let allowed = match actor {
            Actor::OwnerForce => true,
            Actor::Owner => self.allows(from, to, Caller::Owner),
            Actor::Session => self.allows(from, to, Caller::Session),
        };
        if allowed {
            Ok(Move::Change {
                from: from_class,
                to: to_class,
            })
        } else {
            Err(TransitionError::BadTransition {
                from: from.to_owned(),
                to: to.to_owned(),
            })
        }
    }
}

/// The workflows of a plan: the default, and those of the card types that name their own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanWorkflows {
    pub default: Workflow,
    pub types: BTreeMap<String, Workflow>,
}

impl PlanWorkflows {
    /// The workflow cards of `type_name` follow; the default for no type.
    pub fn of(&self, type_name: Option<&str>) -> &Workflow {
        type_name
            .and_then(|t| self.types.get(t))
            .unwrap_or(&self.default)
    }
}

impl From<Workflow> for PlanWorkflows {
    /// Every type follows `default`.
    fn from(default: Workflow) -> Self {
        Self {
            default,
            types: BTreeMap::new(),
        }
    }
}

fn needs_pr(state: &StateDef) -> bool {
    state.review || state.class == StateClass::Done
}

fn require_pr() -> RuleDef {
    RuleDef {
        rule: REQUIRE_FIELD.to_owned(),
        settings: Map::from_iter([("field".to_owned(), Value::from(PR_FIELD))]),
    }
}

fn builtin(
    name: &str,
    states: &[(&str, &str, StateClass)],
    transitions: &[(&str, &str)],
) -> WorkflowDef {
    WorkflowDef {
        name: name.to_owned(),
        states: states
            .iter()
            .map(|&(key, label, class)| StateDef {
                key: key.to_owned(),
                label: label.to_owned(),
                class,
                review: key == "review",
                rules: vec![],
            })
            .collect(),
        initial: states[0].0.to_owned(),
        transitions: transitions
            .iter()
            .map(|&(from, to)| TransitionDef {
                from: from.to_owned(),
                to: to.to_owned(),
                by: vec![Caller::Session, Caller::Owner],
                rules: vec![],
            })
            .collect(),
    }
}
