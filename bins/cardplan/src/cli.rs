//! The command line.

use clap::{
    ArgAction, ArgGroup, Args, CommandFactory as _, FromArgMatches as _, Parser, Subcommand,
};
use std::path::PathBuf;

/// cardplan: one CLI for every card plan.
///
/// Exit codes: 0 success, 1 error, 2 the command line does not parse, 3 a status or
/// note write still to be sent went first and this command was not run, 4 a write's
/// outcome is unknown (the command to rerun it is printed, or, for a status or note
/// write, it stays kept and is sent again first).
#[derive(Debug, Parser)]
#[command(name = "cardplan", version = cardplan_core::VERSION, about)]
pub struct Cli {
    /// Server address; overrides CARDPLAN_SERVER and the saved login.
    #[arg(long, global = true, value_name = "URL")]
    pub server: Option<String>,

    /// Print the server's JSON instead of a table.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Save the server address and a token for it (read from the terminal or stdin).
    Login,
    /// Set the default project for bare card codes and plan slugs (saved in
    /// config.toml, which the CLI owns).
    Use {
        /// Project slug.
        project: String,
    },
    /// Projects.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Plans.
    #[command(subcommand)]
    Plan(PlanCommand),
    /// Data schemas and type settings.
    #[command(subcommand)]
    Schema(SchemaCommand),
    /// A plan's decisions. Those no card recorded are added and superseded here;
    /// decisions are never deleted, only superseded.
    #[command(subcommand)]
    Decision(DecisionCommand),
    /// A plan's milestones.
    #[command(subcommand)]
    Milestone(MilestoneCommand),
    /// A plan's findings (test results).
    #[command(subcommand)]
    Finding(FindingCommand),
    /// Workflows: the states a card moves through, the moves between them, and the rules
    /// on both. The built-in ones never change; a project adds its own.
    #[command(subcommand)]
    Workflow(WorkflowCommand),
    /// Named groups of cards, such as cycles, that projects share.
    #[command(subcommand)]
    Group(GroupCommand),
    /// Cards.
    #[command(subcommand)]
    Card(CardCommand),
    /// Links between cards: `start` (FROM opens once TO is done) or `finish` (FROM is
    /// done only once TO is).
    #[command(subcommand)]
    Link(LinkCommand),
    /// A session's first step: the card, its plan's decisions, its links and readiness,
    /// and each key's version, which the CLI keeps for later writes. With --json, also
    /// `pending`: the write the CLI still has to send again for this card, or null.
    /// Sends the claim id the CLI keeps for the card (or CARDPLAN_CLAIM), so a session
    /// holding the card sees its moves.
    /// Warns when the server answers a version lower than the one kept: its data was
    /// likely reset or rolled back, and `cache clear` starts the kept state over.
    Prime {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
    },
    /// Print a card's opening prompt, composed by the server: exactly as sent when
    /// piped, and on a terminal with hidden characters shown as `?` and a final line
    /// break.
    Prompt {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
        /// Put the prompt on the clipboard instead of printing it, cleaned as on a
        /// terminal: CRLF read as LF, and hidden characters shown as `?`.
        #[arg(long)]
        copy: bool,
    },
    /// The cards that can start in every active plan: plan by plan, then by lane,
    /// then by how many cards each would unlock.
    Next {
        /// Only the cards for you (types handled by the owner) or for an agent
        /// (types handled by sessions). A card whose type its plan's type settings do not
        /// define is for neither: only `next` without --who lists it.
        #[arg(long, value_enum)]
        who: Option<Who>,
        /// Only the cards of this phase.
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        phase: Option<String>,
    },
    /// The cards that wait, with the cards they wait on, and the cards in progress.
    Blocked,
    /// Move a card to STATE. Moving into an active state claims the card, and the CLI
    /// keeps the claim id it answers. A write still to be sent for this card goes
    /// first, alone, and this command is not run (exit 3).
    Status(Box<StatusArgs>),
    /// Change only a card's note. A session sends the claim id the CLI keeps for the
    /// card (or --claim / CARDPLAN_CLAIM). A write still to be sent for this card goes
    /// first, alone, and this command is not run (exit 3).
    Note {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
        /// The note (at most 200 characters).
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// The card's workflow version; the version the CLI kept when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        /// The claim id to send instead of the one the CLI kept (CARDPLAN_CLAIM too,
        /// with this flag first), for when this machine's state is gone; kept once the
        /// write succeeds.
        #[arg(long, value_name = "ID")]
        claim: Option<String>,
        /// Send the write with no claim id, not even a kept one or CARDPLAN_CLAIM
        /// (rerun lines use it for a write first sent without one).
        #[arg(long, conflicts_with = "claim")]
        no_claim: bool,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Reserved numbers (such as Rx9-57 or HW-18): `reserve NAMESPACE VALUE --card
    /// REF` gives a number to a card (owner). A namespace is shared by every project, and
    /// a number taken once, released or not, is refused; numbers compare without
    /// whitespace, case or width differences.
    Reserve(ReserveArgs),
    /// Print a plan's content as YAML, for a backup or a batch edit: its settings,
    /// lanes, phases, links, schemas (the project layer read-only), milestones, decisions,
    /// findings, and its cards with their live reserved numbers and versions (an apply
    /// refuses a change to a group edited since, 409). Card states, claims,
    /// notes, the inbox and events are not content and stay out. On a terminal, hidden
    /// characters show as `?`: redirect to a file for an exact copy.
    Export {
        /// PROJECT/PLAN, or PLAN in the default project.
        plan: String,
    },
    /// Import an artifact plan snapshot (owner), then check every card against it.
    #[command(subcommand)]
    Import(ImportCommand),
    /// Write a plan file (YAML, as `export` prints it) to a plan (owner): rows and cards
    /// upsert by their keys and codes, nothing is deleted, and the whole file is refused
    /// or applied at once. `--check` shows what would change and writes nothing. A rerun
    /// sends a saved request: the plan, `--if-version`, `--write-id` and `--from-file`.
    #[command(group(ArgGroup::new("source").required(true).args(["file", "from_file"])))]
    Apply(ApplyArgs),
    /// The CLI's local state.
    #[command(subcommand)]
    Cache(CacheCommand),
    /// What sessions left for you: things to do and questions to answer.
    Inbox {
        #[command(subcommand)]
        command: Option<InboxCommand>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ImportCommand {
    /// Import an artifact snapshot (JSON): with --project, every plan and card into a
    /// project that holds nothing yet; with --status-only --plan, only the states, notes
    /// and times of that plan's cards, which must all be untouched. Then read the plan's
    /// cards back and report, per card, whether content, state, note, time and links
    /// match the snapshot (exit 1 when any differ), and list what the import asks a
    /// person to review.
    #[command(group(ArgGroup::new("into").required(true).args(["project", "status_only"])))]
    Artifact {
        /// The snapshot file.
        file: PathBuf,
        /// The project to import into: it must exist and hold nothing yet.
        #[arg(long, conflicts_with_all = ["status_only", "plan"])]
        project: Option<String>,
        /// Write only the states, notes and times of one plan's untouched cards.
        #[arg(long, requires = "plan")]
        status_only: bool,
        /// PROJECT/PLAN, or PLAN in the default project, for --status-only.
        #[arg(long, requires = "status_only")]
        plan: Option<String>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct ReserveArgs {
    #[command(subcommand)]
    pub command: Option<ReserveCommand>,
    /// The namespace: a lowercase letter, then lowercase letters, digits or `-` (such
    /// as backlog, test or device); not ls, release or help.
    #[arg(required = true)]
    pub namespace: Option<String>,
    /// The number, kept as written.
    #[arg(required = true, allow_hyphen_values = true)]
    pub value: Option<String>,
    /// The card that takes the number: PROJECT/CODE, or CODE in the default project.
    #[arg(long, required = true, value_name = "REF")]
    pub card: Option<CardArg>,
    #[command(flatten)]
    pub write: WriteOpts,
}

/// The arguments of `apply`.
#[derive(Debug, Args)]
pub struct ApplyArgs {
    /// The plan file.
    #[arg(short = 'f', long = "file", value_name = "FILE")]
    pub file: Option<PathBuf>,
    /// PROJECT/PLAN, or PLAN in the default project; a file that names another plan is
    /// refused.
    #[arg(long)]
    pub plan: String,
    /// Show what an apply would change; nothing is written.
    #[arg(long, conflicts_with_all = ["write_id", "from_file"])]
    pub check: bool,
    /// The plan's version to write over, as `apply --check` or `plan show` prints it
    /// (a file holds none): another answers a conflict.
    #[arg(long, value_name = "V")]
    pub if_version: Option<u64>,
    /// Send this request body as it is (what a rerun line names).
    #[arg(long, value_name = "FILE", requires = "write_id")]
    pub from_file: Option<PathBuf>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Debug, Subcommand)]
pub enum ReserveCommand {
    /// The numbers on the cards you read, released ones included.
    Ls {
        /// Only this namespace's numbers.
        #[arg(long)]
        namespace: Option<String>,
        /// Only this card's numbers: PROJECT/CODE, or CODE in the default project.
        #[arg(long, value_name = "REF")]
        card: Option<CardArg>,
    },
    /// Release a number given by mistake (owner): it stays taken and is never given
    /// again. Any spelling of the number finds it.
    Release {
        /// The namespace.
        namespace: String,
        /// The number.
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// Delete the state the CLI keeps for this server (claim ids, versions and pending
    /// writes) of every card, one project or one card, for every token and session,
    /// each card inside its lock. Stop the CLI's
    /// other runs on this machine first.
    Clear {
        /// Only this project's cards (PROJECT), or only one card (PROJECT/CODE).
        target: Option<String>,
    },
}

/// Who `next` lists cards for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Who {
    You,
    Agent,
}

impl Who {
    /// The value the API takes.
    pub fn as_str(self) -> &'static str {
        match self {
            Who::You => "you",
            Who::Agent => "agent",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum InboxCommand {
    /// Mark an inbox item handled (owner).
    Done {
        /// The item's id, as `cardplan inbox` lists it.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[command(flatten)]
        write: WriteOpts,
    },
}

impl Cli {
    /// Parses `args`. A `--finish` after `card add --link CODE` makes that link a
    /// finish link, which takes the order of the arguments.
    pub fn parse_args<I, T>(args: I) -> Result<Cli, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let matches = Cli::command().try_get_matches_from(args)?;
        let mut cli = Cli::from_arg_matches(&matches)?;
        let add = matches
            .subcommand_matches("card")
            .and_then(|m| m.subcommand_matches("add"));
        if let (Command::Card(CardCommand::Add { links, .. }), Some(add)) = (&mut cli.command, add)
        {
            let at: Vec<usize> = add.indices_of("links").into_iter().flatten().collect();
            // Only when given: a left-out flag has no indices to read.
            let given = add.value_source("finish") == Some(clap::parser::ValueSource::CommandLine);
            let finishes = add.indices_of("finish").filter(|_| given);
            let refuse = |message: &str| {
                let mut root = Cli::command();
                // Building names each subcommand's usage after the program.
                root.build();
                let add = root
                    .find_subcommand_mut("card")
                    .and_then(|c| c.find_subcommand_mut("add"))
                    .expect("card add exists");
                add.error(clap::error::ErrorKind::ArgumentConflict, message)
            };
            for finish in finishes.into_iter().flatten() {
                match at.iter().rposition(|&l| l < finish) {
                    Some(i) if links[i].finish => {
                        return Err(refuse("each --link takes one --finish"));
                    }
                    Some(i) => links[i].finish = true,
                    None => {
                        return Err(refuse("--finish must follow the --link it applies to"));
                    }
                }
            }
        }
        Ok(cli)
    }
}

/// A link `card add` makes: the target's code, and whether it is a finish link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewLink {
    pub to: String,
    pub finish: bool,
}

impl std::str::FromStr for NewLink {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(NewLink {
            to: s.to_owned(),
            finish: false,
        })
    }
}

/// `cardplan status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// PROJECT/CODE, or CODE in the default project.
    pub card: CardArg,
    /// The state to move to.
    pub state: String,
    /// The note (at most 200 characters).
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub note: Option<String>,
    /// The pull request number.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub pr: Option<i64>,
    /// Remove the pull request number.
    #[arg(long, conflicts_with = "pr")]
    pub clear_pr: bool,
    /// Something left for the owner to do; repeat for more.
    #[arg(long = "todo", value_name = "TEXT", allow_hyphen_values = true)]
    pub todo: Vec<String>,
    /// A question for the owner; repeat for more.
    #[arg(long = "ask", value_name = "QUESTION", allow_hyphen_values = true)]
    pub ask: Vec<String>,
    /// The card's workflow version; the version the CLI kept when left out (read from
    /// the server when it kept none).
    #[arg(long, value_name = "V")]
    pub if_version: Option<u64>,
    /// The claim id to send instead of the one the CLI kept (CARDPLAN_CLAIM too, with
    /// this flag first), for when this machine's state is gone; kept once the write
    /// succeeds.
    #[arg(long, value_name = "ID")]
    pub claim: Option<String>,
    /// Send the write with no claim id, not even a kept one or CARDPLAN_CLAIM (rerun
    /// lines use it for a write first sent without one).
    #[arg(long, conflicts_with = "claim")]
    pub no_claim: bool,
    /// Skip the transition table, the PR check and readiness (owner).
    #[arg(long)]
    pub force: bool,
    /// Skip the finish links' check when finishing (owner).
    #[arg(long)]
    pub ignore_gates: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

/// Options every write takes.
#[derive(Debug, Args)]
pub struct WriteOpts {
    /// The write's id; pass the one a rerun line prints to get the original result back.
    #[arg(long, value_name = "ID")]
    pub write_id: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Add a project (owner).
    Add {
        /// Project slug.
        slug: String,
        /// The repository, OWNER/NAME.
        #[arg(long, value_name = "OWNER/NAME")]
        repo: Option<String>,
        /// Display name; defaults to the slug.
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum PlanCommand {
    /// Add a plan (owner).
    Add {
        /// PROJECT/PLAN, or PLAN in the default project.
        plan: String,
        #[arg(long)]
        title: String,
        /// A built-in workflow, such as merge, or one of the project's; TYPE=NAME gives
        /// the cards of one type their own. Repeat it for each; one without TYPE is
        /// needed.
        #[arg(long = "workflow", value_name = "[TYPE=]NAME", required = true)]
        workflows: Vec<String>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// List the plans of a project.
    Ls {
        /// Project slug; defaults to the default project.
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
    },
    /// Show a plan: its settings, lanes, phases, links, milestones, decisions and cards.
    Show {
        /// PROJECT/PLAN, or PLAN in the default project.
        plan: String,
    },
    /// Edit a plan's settings (owner). With no setting flags, opens $EDITOR on the
    /// settings a PATCH can write and sends what changed. A rerun sends a saved
    /// request: the plan, `--write-id` and `--from-file` only.
    Edit(Box<PlanEdit>),
}

/// The arguments of `plan edit`.
#[derive(Debug, Args)]
pub struct PlanEdit {
    /// PROJECT/PLAN, or PLAN in the default project.
    pub plan: String,
    /// The plan's title.
    #[arg(long)]
    pub title: Option<String>,
    /// The line above the title.
    #[arg(long)]
    pub kicker: Option<String>,
    /// The plan's lede, as text (not a file); --unset lede clears it.
    #[arg(long)]
    pub lede: Option<String>,
    /// The plan's revision label.
    #[arg(long)]
    pub revision: Option<String>,
    /// A built-in workflow, or one of the project's; TYPE=NAME gives the cards of one
    /// type their own. Repeat it for each: those given replace the plan's, so one without
    /// TYPE is needed. The plan's cards must fit the new ones; see --move.
    #[arg(long = "workflow", value_name = "[TYPE=]NAME")]
    pub workflows: Vec<String>,
    /// Move the cards in state FROM, which their new workflow does not have, to its state
    /// TO of the same class. Repeat it for each.
    #[arg(long = "move", value_name = "FROM=TO", requires = "workflows")]
    pub moves: Vec<String>,
    /// What the plan calls its lanes.
    #[arg(long)]
    pub lane_label: Option<String>,
    /// Read the plan's preamble from FILE.
    #[arg(long, value_name = "FILE")]
    pub preamble_file: Option<PathBuf>,
    /// Read the plan's op preamble from FILE.
    #[arg(long, value_name = "FILE")]
    pub op_preamble_file: Option<PathBuf>,
    /// A lane, KEY=TITLE. Repeat it for each lane: the lanes given replace the
    /// plan's lanes, in order, and a lane kept by key keeps its note.
    #[arg(long = "lane", value_name = "KEY=TITLE")]
    pub lanes: Vec<String>,
    /// A phase, KEY=TITLE; as --lane.
    #[arg(long = "phase", value_name = "KEY=TITLE")]
    pub phases: Vec<String>,
    /// A header link, LABEL=URL. Repeat it for each link: the links given replace
    /// the plan's links, in order.
    #[arg(long = "link", value_name = "LABEL=URL")]
    pub links: Vec<String>,
    /// Clear a setting: kicker, lede, revision, preamble or op_preamble, or empty
    /// a list: lanes, phases or links. Repeat it for each.
    #[arg(long, value_name = "KEY")]
    pub unset: Vec<String>,
    /// The plan's version; read from the server when left out.
    #[arg(long, value_name = "V")]
    pub if_version: Option<u64>,
    /// Send this request body as it is (what a rerun line names).
    #[arg(
        long,
        value_name = "FILE",
        requires = "write_id",
        conflicts_with_all = [
            "title", "kicker", "lede", "revision", "workflows", "moves", "lane_label",
            "preamble_file", "op_preamble_file", "lanes", "phases", "links", "unset",
            "if_version",
        ]
    )]
    pub from_file: Option<PathBuf>,
    #[command(flatten)]
    pub write: WriteOpts,
}

/// Which layer a schema command reads or writes: a project's, or one plan's.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("scope").args(["project", "plan"])))]
pub struct SchemaScope {
    /// The project layer of this project (the default project when neither is given).
    #[arg(long, value_name = "PROJECT")]
    pub project: Option<String>,
    /// A plan's layer: PROJECT/PLAN, or PLAN in the default project.
    #[arg(long, value_name = "PLAN")]
    pub plan: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum SchemaCommand {
    /// List the schemas in use, merged; with --raw, the layer's own definitions and
    /// their versions.
    Ls {
        #[command(flatten)]
        scope: SchemaScope,
        /// Show the layer's own definitions and versions instead of the merged schemas.
        #[arg(long)]
        raw: bool,
    },
    /// Add or extend a data schema, or write type settings under the name `type` (owner).
    #[command(group(ArgGroup::new("source").required(true).args(["file", "from_file"])))]
    Put {
        /// Schema name.
        name: String,
        #[command(flatten)]
        scope: SchemaScope,
        /// The definition, as JSON.
        #[arg(short = 'f', long = "file", value_name = "FILE")]
        file: Option<PathBuf>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            conflicts_with = "if_version",
            requires = "write_id"
        )]
        from_file: Option<PathBuf>,
        /// The layer's current version (0 for a new one); read from the server when left
        /// out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

/// The plan of a decision, milestone or finding command.
#[derive(Debug, Args)]
pub struct PlanArg {
    /// PROJECT/PLAN, or PLAN in the default project.
    #[arg(long)]
    pub plan: String,
}

#[derive(Debug, Subcommand)]
pub enum DecisionCommand {
    /// Add a decision that no card recorded (owner). A rerun sends a saved request:
    /// `--plan` and `--from-file` only.
    Add {
        #[command(flatten)]
        plan: PlanArg,
        #[arg(long, required_unless_present = "from_file")]
        title: Option<String>,
        /// The decision's text.
        #[arg(long, required_unless_present = "from_file")]
        body: Option<String>,
        /// A short reference, such as where it was decided.
        #[arg(long = "ref", value_name = "REF")]
        reference: Option<String>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["title", "body", "reference"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// List the plan's decisions, superseded ones included.
    Ls {
        #[command(flatten)]
        plan: PlanArg,
    },
    /// Mark decision ID as superseded by the decision `--by` names, any other decision
    /// of the plan whose successors do not lead back to ID (owner). A decision a card
    /// recorded is managed only by that card.
    Supersede {
        /// The decision's id, as `decision ls` shows it.
        id: u64,
        #[command(flatten)]
        plan: PlanArg,
        /// The id of the decision that supersedes it.
        #[arg(long, value_name = "ID", required_unless_present = "from_file")]
        by: Option<u64>,
        /// The plan's version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["by", "if_version"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum MilestoneCommand {
    /// Add a milestone (owner). A rerun sends a saved request: `--plan` and
    /// `--from-file` only.
    Add {
        /// The milestone's code, unique in the plan.
        #[arg(required_unless_present = "from_file")]
        code: Option<String>,
        #[command(flatten)]
        plan: PlanArg,
        #[arg(long, required_unless_present = "from_file")]
        title: Option<String>,
        /// What the milestone is about.
        #[arg(long)]
        body: Option<String>,
        /// The lane key it belongs to.
        #[arg(long)]
        lane: Option<String>,
        /// A card of the project it waits on. Repeat it for each card.
        #[arg(long = "dep", value_name = "CODE")]
        deps: Vec<String>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["code", "title", "body", "lane", "deps"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// List the plan's milestones.
    Ls {
        #[command(flatten)]
        plan: PlanArg,
    },
    /// Edit milestone ID (owner): the fields given change, the rest stay. A rerun sends
    /// a saved request: the id, `--plan` and `--from-file` only.
    Edit {
        /// The milestone's id, as `milestone ls` shows it.
        id: u64,
        #[command(flatten)]
        plan: PlanArg,
        /// A new code.
        #[arg(long)]
        code: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        lane: Option<String>,
        /// A card it waits on. Repeat it for each card: the cards given replace its
        /// cards.
        #[arg(long = "dep", value_name = "CODE")]
        deps: Vec<String>,
        /// Clear body or lane, or empty deps. Repeat it for each.
        #[arg(long, value_name = "KEY")]
        unset: Vec<String>,
        /// The plan's version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["code", "title", "body", "lane", "deps", "unset", "if_version"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum FindingCommand {
    /// Add a finding (owner). A rerun sends a saved request: `--plan` and `--from-file`
    /// only.
    Add {
        /// What was tested.
        #[arg(required_unless_present = "from_file")]
        item: Option<String>,
        #[command(flatten)]
        plan: PlanArg,
        /// pass, fail or new.
        #[arg(long, required_unless_present = "from_file", value_parser = ["pass", "fail", "new"])]
        result: Option<String>,
        /// What was seen.
        #[arg(long)]
        said: Option<String>,
        /// The card of the project it belongs to.
        #[arg(long, value_name = "CODE")]
        card: Option<String>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["item", "result", "said", "card"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// List the plan's findings.
    Ls {
        #[command(flatten)]
        plan: PlanArg,
    },
    /// Edit finding ID (owner); it keeps its number. A rerun sends a saved request: the
    /// id, `--plan` and `--from-file` only.
    Edit {
        /// The finding's id, as `finding ls` shows it.
        id: u64,
        #[command(flatten)]
        plan: PlanArg,
        #[arg(long)]
        item: Option<String>,
        /// pass, fail or new.
        #[arg(long, value_parser = ["pass", "fail", "new"])]
        result: Option<String>,
        #[arg(long)]
        said: Option<String>,
        #[arg(long, value_name = "CODE")]
        card: Option<String>,
        /// Clear said or card. Repeat it for each.
        #[arg(long, value_name = "KEY")]
        unset: Vec<String>,
        /// The plan's version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["item", "result", "said", "card", "unset", "if_version"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

/// The fields `group add` and `group edit` both take.
#[derive(Debug, Args)]
pub struct GroupFields {
    /// A project the group is open to; repeat it for each. An edit replaces the whole
    /// list; a new group without it is open to the default project.
    #[arg(long = "project", value_name = "PROJECT")]
    pub projects: Vec<String>,
    /// What the group is about.
    #[arg(long)]
    pub body: Option<String>,
    /// The first day.
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// The last day.
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Its place in the dimension; a new group goes last when left out.
    #[arg(long, value_name = "N")]
    pub order: Option<u64>,
}

#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// List the built-in workflows and the project's own.
    Ls {
        /// Project slug; the default project when left out.
        #[arg(long)]
        project: Option<String>,
    },
    /// Show a workflow's states, moves and rules; with --json, what `add` and `edit` read.
    Show {
        name: String,
        /// Project slug; the default project when left out.
        #[arg(long)]
        project: Option<String>,
    },
    /// Add a workflow to a project (owner), as a copy of another or from a file. A rerun
    /// sends a saved request: the name, `--project` and `--from-file` only.
    #[command(group(ArgGroup::new("source").required(true).args(["copy_of", "file", "from_file"])))]
    Add {
        /// Lowercase words joined by hyphens; not a built-in workflow's name.
        name: String,
        /// Project slug; the default project when left out.
        #[arg(long)]
        project: Option<String>,
        /// Copy this workflow, a built-in one or the project's.
        #[arg(long, value_name = "NAME")]
        copy_of: Option<String>,
        /// The workflow (JSON), as `workflow show --json` prints one: `initial`, `states`
        /// and `transitions`. Its name and version are not read.
        #[arg(short, long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(long, value_name = "FILE", requires = "write_id")]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Change a workflow of the project (owner) to what a file says. The cards that follow
    /// it stay as they are, unless a state they are in goes away; see --move. A rerun
    /// sends a saved request: the name, `--project` and `--from-file` only.
    #[command(group(ArgGroup::new("source").required(true).args(["file", "from_file"])))]
    Edit {
        name: String,
        /// Project slug; the default project when left out.
        #[arg(long)]
        project: Option<String>,
        /// The workflow (JSON), as `workflow show --json` prints it, with any of
        /// `initial`, `states` and `transitions`; a part left out stays.
        #[arg(short, long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Move the cards in state FROM, which goes away, to state TO of the same class.
        /// Repeat it for each.
        #[arg(long = "move", value_name = "FROM=TO", conflicts_with = "from_file")]
        moves: Vec<String>,
        /// The workflow's version; the file's when it has one, else read from the server.
        #[arg(long, value_name = "V", conflicts_with = "from_file")]
        if_version: Option<u64>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(long, value_name = "FILE", requires = "write_id")]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Debug, Subcommand)]
pub enum GroupCommand {
    /// Add a group (owner). A rerun sends a saved request: `--from-file` only.
    Add {
        /// What kind of group it is, such as cycle: a lowercase letter, then lowercase
        /// letters, digits or `_`.
        #[arg(required_unless_present = "from_file")]
        dimension: Option<String>,
        /// The group's key, such as 2026-w52, unique in the dimension across projects; it
        /// never changes.
        #[arg(required_unless_present = "from_file")]
        key: Option<String>,
        #[arg(long, required_unless_present = "from_file")]
        title: Option<String>,
        #[command(flatten)]
        fields: GroupFields,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = [
                "dimension", "key", "title", "projects", "body", "from", "to", "order",
            ]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// List the groups open to the projects you read, closed ones included.
    Ls {
        /// Only this dimension's groups, such as cycle.
        dimension: Option<String>,
        /// Only the groups open to this project.
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
    },
    /// Edit group ID (owner): the fields given change, the rest stay. A rerun sends a
    /// saved request: the id and `--from-file` only.
    Edit {
        /// The group's id, as `group ls` shows it.
        id: u64,
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        fields: GroupFields,
        /// Close the group.
        #[arg(long)]
        close: bool,
        /// Open a closed group again.
        #[arg(long, conflicts_with = "close")]
        reopen: bool,
        /// Clear body, from or to. Repeat it for each.
        #[arg(long, value_name = "KEY")]
        unset: Vec<String>,
        /// The group's version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = [
                "title", "projects", "body", "from", "to", "order", "close", "reopen",
                "unset", "if_version",
            ]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

/// A card: `PROJECT/CODE`, or `CODE` in the default project.
pub type CardArg = String;

#[derive(Debug, Subcommand)]
pub enum CardCommand {
    /// Add a card (owner). A rerun sends a saved request: `--plan` and `--from-file` only.
    Add {
        /// The card's code.
        #[arg(required_unless_present = "from_file")]
        code: Option<String>,
        /// PROJECT/PLAN, or PLAN in the default project.
        #[arg(long)]
        plan: String,
        #[arg(long, required_unless_present = "from_file")]
        title: Option<String>,
        /// The card's type, as the type settings name it.
        #[arg(
            long = "type",
            value_name = "TYPE",
            required_unless_present = "from_file"
        )]
        type_name: Option<String>,
        /// Set a field: SCHEMA.FIELD=VALUE. Repeat it for each item of a list field.
        #[arg(long, value_name = "SCHEMA.FIELD=VALUE")]
        set: Vec<String>,
        /// Link to a card the new one waits on before it opens; follow it with
        /// `--finish` for a card it waits on before it is done.
        #[arg(long = "link", value_name = "CODE")]
        links: Vec<NewLink>,
        /// Make the --link before it a finish link.
        #[arg(long, action = ArgAction::Append, num_args = 0, default_missing_value = "true", requires = "links")]
        finish: Vec<bool>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["code", "title", "type_name", "set", "links"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Edit a card's content (owner). With no content flags, opens $EDITOR on the
    /// fields a PATCH can write and sends what changed. A rerun sends a saved request:
    /// the card and `--from-file` only.
    Edit {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
        #[arg(long)]
        title: Option<String>,
        /// Set a field: SCHEMA.FIELD=VALUE. Repeat it for each item of a list field;
        /// the items replace the list.
        #[arg(long, value_name = "SCHEMA.FIELD=VALUE")]
        set: Vec<String>,
        /// Clear a field: SCHEMA.FIELD. A data schema with every field cleared is
        /// cleared whole, as a type change that drops it needs; so is a plugin, when the
        /// edit changes the type or clears a required field.
        #[arg(long, value_name = "SCHEMA.FIELD")]
        unset: Vec<String>,
        /// Merge the card into another card of the project.
        #[arg(long, value_name = "CODE", conflicts_with = "unmerge")]
        merged_into: Option<String>,
        /// Merge an active card too, dropping its claim: with --merged-into, or in
        /// the editor when the edit merges the card.
        #[arg(long, conflicts_with = "unmerge")]
        force: bool,
        /// Undo the card's merge.
        #[arg(long)]
        unmerge: bool,
        /// The version of a key the edit writes, KEY=V (title or a schema name); read
        /// from the server when left out. Repeat it for each key.
        #[arg(long, value_name = "KEY=V")]
        if_version: Vec<String>,
        /// Send this request body as it is (what a rerun line names).
        #[arg(
            long,
            value_name = "FILE",
            requires = "write_id",
            conflicts_with_all = ["title", "set", "unset", "merged_into", "unmerge", "force", "if_version"]
        )]
        from_file: Option<PathBuf>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Show a card: its state, links, the cards it blocks and its fields by schema.
    Show {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
    },
    /// List cards. With --json, each card also carries its plan.
    Ls {
        /// PROJECT/PLAN, or PLAN in the default project; every plan of the default
        /// project when left out.
        #[arg(long)]
        plan: Option<String>,
        /// Only cards that can start.
        #[arg(long)]
        ready: bool,
        #[arg(long)]
        state: Option<String>,
        #[arg(long = "type", value_name = "TYPE")]
        type_name: Option<String>,
        /// SCHEMA.FIELD=VALUE, on an indexed field.
        #[arg(long = "where", value_name = "SCHEMA.FIELD=VALUE")]
        filters: Vec<String>,
    },
    /// Archive a card (owner).
    Archive {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
        /// Archive an active card too, dropping its claim.
        #[arg(long)]
        force: bool,
        /// The card's lifecycle version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Unarchive a card (owner).
    Unarchive {
        /// PROJECT/CODE, or CODE in the default project.
        card: CardArg,
        /// The card's lifecycle version; read from the server when left out.
        #[arg(long, value_name = "V")]
        if_version: Option<u64>,
        #[command(flatten)]
        write: WriteOpts,
    },
}

/// Options of `link add` and `link rm`.
#[derive(Debug, Args)]
pub struct LinkArgs {
    /// The card the link goes from: PROJECT/CODE, or CODE in the default project.
    pub from: CardArg,
    /// The card it goes to, in the same project.
    pub to: String,
    /// A finish link instead of a start link.
    #[arg(long)]
    pub finish: bool,
    /// The FROM card's links version; read from the server when left out.
    #[arg(long, value_name = "V")]
    pub if_version: Option<u64>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Debug, Subcommand)]
pub enum LinkCommand {
    /// Add a link (owner).
    Add(LinkArgs),
    /// Remove a link (owner).
    Rm(LinkArgs),
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_from_file_rerun_takes_no_version_flag_and_needs_its_write_id() {
        let put = ["cardplan", "schema", "put", "risk", "--from-file=f"];
        let err = Cli::try_parse_from([&put[..], &["--write-id=a", "--if-version=1"]].concat())
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        let err = Cli::try_parse_from(put).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn schema_put_takes_at_most_one_scope_and_exactly_one_source() {
        for args in [
            &["cardplan", "schema", "put", "risk"][..],
            &[
                "cardplan",
                "schema",
                "put",
                "risk",
                "-f",
                "x",
                "--from-file=y",
                "--write-id=a",
            ][..],
            &[
                "cardplan",
                "schema",
                "put",
                "risk",
                "-f",
                "x",
                "--project=d",
                "--plan=d/r",
            ][..],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
        assert!(Cli::try_parse_from(["cardplan", "schema", "put", "risk", "-f", "x"]).is_ok());
    }

    #[test]
    fn a_finish_flag_marks_the_link_before_it() {
        let cli = Cli::parse_args([
            "cardplan",
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--link",
            "C3",
            "--finish",
            "--link",
            "D5",
            "--finish",
            "--link=E1",
        ])
        .unwrap();
        let Command::Card(CardCommand::Add { links, .. }) = cli.command else {
            panic!("not card add")
        };
        let kinds: Vec<(&str, bool)> = links.iter().map(|l| (l.to.as_str(), l.finish)).collect();
        assert_eq!(kinds, [("C3", true), ("D5", true), ("E1", false)]);
    }

    #[test]
    fn a_finish_flag_before_any_link_is_refused() {
        let err = Cli::parse_args([
            "cardplan",
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--finish",
            "--link=C3",
            "--finish",
        ])
        .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        assert!(err.to_string().contains("cardplan card add"), "{err}");

        // A second --finish for the same link is refused, not dropped.
        let err = Cli::parse_args([
            "cardplan",
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--link=C3",
            "--link=D5",
            "--finish",
            "--finish",
        ])
        .unwrap_err();
        assert!(err.to_string().contains("one --finish"), "{err}");
    }

    #[test]
    fn a_card_add_rerun_takes_no_content_flags() {
        let base = [
            "cardplan",
            "card",
            "add",
            "--plan=demo/r",
            "--from-file=f",
            "--write-id=a",
        ];
        assert!(Cli::parse_args(base).is_ok());
        for extra in ["C4", "--title=t", "--set=a.b=c", "--link=C3", "--type=code"] {
            let args = [&base[..], &[extra]].concat();
            assert!(Cli::parse_args(args).is_err(), "{extra}");
        }
    }

    #[test]
    fn import_artifact_takes_a_project_or_a_status_only_plan() {
        let base = ["cardplan", "import", "artifact", "s.json"];
        for extra in [
            &[][..],
            &["--status-only"][..],
            &["--plan=d/main"][..],
            &["--project=d", "--status-only", "--plan=d/main"][..],
            &["--project=d", "--plan=d/main"][..],
        ] {
            let args = [&base[..], extra].concat();
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        for extra in [
            &["--project=d"][..],
            &["--status-only", "--plan=d/main"][..],
        ] {
            let args = [&base[..], extra].concat();
            assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
        }
    }
}
