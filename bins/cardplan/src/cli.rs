//! The command line.

use clap::{Args, Parser, Subcommand};

/// cardplan: one CLI for every card plan.
///
/// Exit codes: 0 success, 1 error, 2 the command line does not parse, 4 a write's
/// outcome is unknown (the command to rerun it is printed).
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
        /// A built-in workflow, such as merge.
        #[arg(long)]
        workflow: String,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
