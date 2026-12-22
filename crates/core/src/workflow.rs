use std::collections::HashSet;
use std::fmt;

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
}

/// One allowed transition of a workflow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitionDef {
    /// The state the card is in.
    pub from: String,
    /// The state the card moves to.
    pub to: String,
    /// Whether a session, or the owner without force, may take this transition. The
    /// owner with force may take any transition.
    pub session_ok: bool,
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
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "workflow name is empty"),
            Self::EmptyStateKey => write!(f, "state key is empty"),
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
        }
    }
}

impl std::error::Error for WorkflowError {}

/// Who asks for a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor {
    /// A session token: only transitions marked `session_ok`.
    Session,
    /// The owner without force: the same transitions as a session.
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
                if !keys.contains(k.as_str()) {
                    return Err(WorkflowError::UnknownTransitionState(k.clone()));
                }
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

    /// Both built-in workflows, `merge` first.
    pub fn builtins() -> [Self; 2] {
        [Self::merge(), Self::deferrable()]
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
        self.def
            .states
            .iter()
            .find(|s| s.key == key)
            .map(|s| s.class)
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
        let allowed = actor == Actor::OwnerForce
            || self
                .def
                .transitions
                .iter()
                .any(|t| t.from == from && t.to == to && t.session_ok);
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
            })
            .collect(),
        initial: states[0].0.to_owned(),
        transitions: transitions
            .iter()
            .map(|&(from, to)| TransitionDef {
                from: from.to_owned(),
                to: to.to_owned(),
                session_ok: true,
            })
            .collect(),
    }
}
