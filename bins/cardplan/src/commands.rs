//! The commands. Each write resolves into a fixed [`Write`] first (see
//! [`crate::write`]).

use crate::cli::{Cli, Command, PlanCommand, ProjectCommand, WriteOpts};
use crate::client::{Api, Client, Failure, Method};
use crate::output;
use crate::settings::{Credentials, Env, Settings};
use crate::target;
use crate::write::{self, Write};
use serde_json::{Map, Value, json};
use std::io::{BufRead as _, IsTerminal as _};

/// Runs the command line.
pub fn run(cli: &Cli, env: &Env) -> Result<(), Failure> {
    match &cli.command {
        // Setting the default project needs no server.
        Command::Use { project } => {
            let slug = target::project(Some(project), None)?;
            let path = env.save_project(&slug)?;
            println!("Default project is now {slug} ({})", path.display());
            if let Some(other) = env.vars.get("CARDPLAN_PROJECT").filter(|p| **p != slug) {
                eprintln!("warning: CARDPLAN_PROJECT={other} is set and still overrides it");
            }
            Ok(())
        }
        Command::Login => login(env, &Settings::for_login(env, cli.server.as_deref())?),
        command => {
            let settings = Settings::resolve(env, cli.server.as_deref())?;
            let client = Client::new(&settings)?;
            let mut prepared = prepare(command, settings.default_project.as_deref())?;
            if cli.json {
                // The rerun prints what the original command would have.
                prepared.write.rerun.insert(0, "--json".into());
            }
            let response = prepared.send(&client)?;
            if cli.json {
                output::json(&response);
            } else {
                println!("{}", done_line(command, &response));
            }
            Ok(())
        }
    }
}

/// `cardplan login`: checks a token against the server, then saves both.
fn login(env: &Env, settings: &Settings) -> Result<(), Failure> {
    // Refuse before the user types a token that could not be sent anyway.
    token_allowed(settings)?;
    let token = read_token()?;
    let client = Client::with_token(&settings.server, token.clone(), settings)?;
    let path = check_and_save(env, settings, token, &client)?;
    println!(
        "Logged in to {}; credentials saved in {}",
        settings.server.as_str(),
        path.display()
    );
    Ok(())
}

/// Refuses a server that may not carry a token.
fn token_allowed(settings: &Settings) -> Result<(), Failure> {
    if settings.server.may_carry_token() {
        return Ok(());
    }
    Err(Failure::Local(format!(
        "refusing to send a token to {} over plain http://; use https:// or a loopback address",
        settings.server.as_str()
    )))
}

/// Saves the login once the server has answered the project listing with `token`.
fn check_and_save(
    env: &Env,
    settings: &Settings,
    token: String,
    api: &dyn Api,
) -> Result<std::path::PathBuf, Failure> {
    let listed = api.get("/api/v1/projects")?;
    if !listed["projects"].is_array() {
        return Err(Failure::Local(format!(
            "{} does not answer like a cardplan server; check the address",
            settings.server.as_str()
        )));
    }
    Ok(env.save_credentials(&Credentials {
        server: settings.server.as_str().to_owned(),
        token,
    })?)
}

/// The token, from the terminal without echo, or the first line of stdin.
fn read_token() -> Result<String, String> {
    let token = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Token: ").map_err(|e| format!("cannot read the token: {e}"))?
    } else {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("cannot read the token: {e}"))?;
        line
    };
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err("no token given".into());
    }
    Ok(token)
}

/// A resolved write and the write id it was given, if any.
#[derive(Debug)]
pub struct Prepared {
    pub write: Write,
    pub write_id: Option<String>,
}

impl Prepared {
    fn new(write: Write, opts: &WriteOpts) -> Prepared {
        Prepared {
            write,
            write_id: opts.write_id.clone(),
        }
    }

    fn send(&self, api: &dyn Api) -> Result<Value, Failure> {
        let id = write::write_id(self.write_id.as_deref())?;
        write::send(api, &self.write, &id)
    }
}

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value serializes")
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// The write a command makes, resolved; a bare plan slug takes the `default` project.
pub fn prepare(command: &Command, default: Option<&str>) -> Result<Prepared, Failure> {
    let prepared = match command {
        Command::Project(ProjectCommand::Add {
            slug,
            repo,
            name,
            write,
        }) => {
            let slug = target::project(Some(slug), None)?;
            let mut b = Map::new();
            let mut rerun = args(&["project", "add", &slug]);
            b.insert("slug".into(), slug.clone().into());
            for (key, value) in [("repo", repo), ("name", name)] {
                if let Some(v) = value {
                    b.insert(key.into(), v.clone().into());
                    // `--key=value`, so a value starting with `-` reads back as a value.
                    rerun.push(format!("--{key}={v}"));
                }
            }
            let w = Write {
                method: Method::Post,
                path: "/api/v1/projects".into(),
                body: body(&Value::Object(b)),
                rerun,
            };
            Prepared::new(w, write)
        }
        Command::Plan(PlanCommand::Add {
            plan,
            title,
            workflow,
            write,
        }) => {
            let p = target::plan(plan, default)?;
            let b =
                json!({"project": p.project, "slug": p.plan, "title": title, "workflow": workflow});
            let w = Write {
                method: Method::Post,
                path: "/api/v1/plans".into(),
                body: body(&b),
                rerun: vec![
                    "plan".into(),
                    "add".into(),
                    p.full(),
                    format!("--title={title}"),
                    format!("--workflow={workflow}"),
                ],
            };
            Prepared::new(w, write)
        }
        Command::Login | Command::Use { .. } => unreachable!("run handles these first"),
    };
    Ok(prepared)
}

/// The line printed after a write succeeds.
fn done_line(command: &Command, response: &Value) -> String {
    match command {
        Command::Project(_) => format!("Added project {}", output::cell(&response["slug"])),
        Command::Plan(_) => format!(
            "Added plan {}/{}",
            output::cell(&response["project"]),
            output::cell(&response["slug"])
        ),
        Command::Login | Command::Use { .. } => unreachable!("run handles these first"),
    }
}

#[cfg(test)]
mod tests;
