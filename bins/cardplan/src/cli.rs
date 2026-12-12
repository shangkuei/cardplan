//! The command line.

use clap::{ArgGroup, Args, Parser, Subcommand};
use std::path::PathBuf;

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
    /// Data schemas and type settings.
    #[command(subcommand)]
    Schema(SchemaCommand),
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
    /// List the plans of a project.
    Ls {
        /// Project slug; defaults to the default project.
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
    },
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
}
