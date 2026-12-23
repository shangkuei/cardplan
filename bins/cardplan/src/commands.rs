//! The commands. Each write resolves into a fixed [`Write`] first (see
//! [`crate::write`]).

use crate::cli::{
    CacheCommand, Cli, Command, PlanCommand, ProjectCommand, SchemaCommand, SchemaScope, WriteOpts,
};
use crate::client::{Api, Client, Failure, Method};
use crate::output;
use crate::settings::{Credentials, Env, Settings};
use crate::target::{self, PlanRef};
use crate::write::{self, BodyFiles, Expect, Media, Write};
use serde_json::{Map, Value, json};
use std::cell::OnceCell;
use std::io::{BufRead as _, IsTerminal as _};
use std::path::Path;

/// Runs the command line.
pub fn run(cli: &Cli, env: &Env) -> Result<(), Failure> {
    match &cli.command {
        // Setting the default project needs no server.
        Command::Use { project } => {
            let slug = target::project(Some(project), None)?;
            let path = env.save_project(&slug)?;
            outln!("Default project is now {slug} ({})", path.display());
            if let Some(other) = env.var("CARDPLAN_PROJECT").filter(|p| *p != slug) {
                errln!("warning: CARDPLAN_PROJECT={other} is set and still overrides it");
            }
            Ok(())
        }
        Command::Login => login(env, &Settings::for_login(env, cli.server.as_deref())?),
        command => {
            let settings = Settings::resolve(env, cli.server.as_deref())?;
            let default = settings.default_project.as_deref();
            // The client is built once something is sent, so a mistake in the arguments
            // is reported before a missing token.
            let cell = OnceCell::new();
            let client = || -> Result<&Client, Failure> {
                if let Some(c) = cell.get() {
                    return Ok(c);
                }
                let c = Client::new(&settings)?;
                Ok(cell.get_or_init(|| c))
            };
            if let Command::Cache(CacheCommand::Clear { target: which }) = command {
                use crate::state::Only;
                let card = match which.as_deref() {
                    Some(arg) if arg.contains('/') => Some(target::card(arg, None)?),
                    _ => None,
                };
                let project = match (&card, which.as_deref()) {
                    (None, Some(p)) => Some(target::project(Some(p), None).map_err(|e| {
                        if target::valid_code(p) {
                            format!("{e}; name one card as PROJECT/CODE")
                        } else {
                            e
                        }
                    })?),
                    _ => None,
                };
                let only = match (&card, &project) {
                    (Some(c), _) => Only::Card(c),
                    (None, Some(p)) => Only::Project(p),
                    (None, None) => Only::All,
                };
                let removed = crate::state::clear(env, &settings.server, only)?;
                if cli.json {
                    output::json(&json!({ "removed": removed }));
                } else {
                    outln!(
                        "Removed {removed} state file(s) kept for {}",
                        settings.server.as_str()
                    );
                }
                return Ok(());
            }
            if let Command::Prime { card } = command {
                let card = target::card(card, default)?;
                let api = client()?;
                let token = settings.token.as_deref().expect("a client has a token");
                let local = crate::state::Local::new(env, &settings.server, token)?;
                let (primed, warnings) =
                    session::prime(api, &local.card(&card), &card, env.var("CARDPLAN_CLAIM"))?;
                for warning in warnings {
                    errln!("warning: {warning}");
                }
                if cli.json {
                    output::json(&primed);
                } else {
                    out!("{}", session::prime_text(&primed));
                }
                return Ok(());
            }
            if let Command::Prompt { card, copy } = command {
                let card = target::card(card, default)?;
                let text = session::prompt(client()?, &card)?;
                if *copy {
                    session::copy(&session::clean(&text), env)?;
                    if cli.json {
                        output::json(&json!({ "ref": card.full(), "copied": true }));
                    } else {
                        errln!("Copied the prompt of {} to the clipboard", card.full());
                    }
                } else if cli.json {
                    output::json(&json!({ "ref": card.full(), "prompt": text }));
                } else if std::io::stdout().is_terminal() {
                    out!("{}", session::printable(&text));
                } else {
                    out!("{text}");
                }
                return Ok(());
            }
            if let Command::Export { plan } = command {
                let plan = target::plan(plan, default)?;
                let text = self::plan::export(client()?, &plan)?;
                if cli.json {
                    output::json(&json!({ "plan": plan.full(), "yaml": text }));
                } else if std::io::stdout().is_terminal() {
                    out!("{}", session::printable(&text));
                } else {
                    out!("{text}");
                }
                return Ok(());
            }
            if let Some(mut resolved) = import::resolve(command, default)? {
                if cli.json {
                    resolved.prepared.write.rerun.insert(0, "--json".into());
                }
                // A snapshot may be large, and the server writes it all at once.
                let api = &Client::new(&settings)?.with_timeout(crate::client::UPLOAD_TIMEOUT);
                let answer = match resolved.prepared.send(api, &BodyFiles::default()) {
                    Err(Failure::Unknown) => {
                        // The rerun sends the file again, so it must hold the same bytes.
                        errln!("Keep the snapshot file unchanged until that rerun has answered");
                        return Err(Failure::Unknown);
                    }
                    answer => answer?,
                };
                // Read back after the write, against the same mapping the server made.
                // A failed read still shows what the server answered.
                let verified = import::mapped(&resolved.prepared.write.body).map(|mapped| {
                    import::verify(
                        &mapped,
                        &resolved.project,
                        resolved.plan.as_ref().map(|p| p.plan.as_str()),
                        // Reads keep the usual timeout.
                        &mut |path: &str| client()?.get(path),
                    )
                });
                let shown = verified.as_ref().map(|(checks, _)| checks.as_slice());
                if cli.json {
                    output::json(&import::json(&answer, shown));
                } else {
                    out!("{}", import::text(&answer, shown));
                }
                let Some((checks, failure)) = verified else {
                    return Err(Failure::Local(
                        "the import was written but not checked: this CLI cannot map the snapshot as the server did".into(),
                    ));
                };
                if let Some(failure) = failure {
                    // The same write id replays the server's answer and checks again.
                    errln!(
                        "The import was written, but some of its cards could not be read back to check them. To check again (the server answers from its receipt and writes nothing more):\n  {}",
                        write::rerun_line(
                            api.server().as_str(),
                            &resolved.prepared.write,
                            &resolved.prepared.write_id,
                            None
                        )
                    );
                    return Err(failure);
                }
                // A snapshot plan with no cards leaves nothing to compare, and nothing wrong.
                return match import::failed(&checks) {
                    0 => Ok(()),
                    n => Err(Failure::Local(format!(
                        "{n} card(s) do not match the snapshot; the import itself was written"
                    ))),
                };
            }
            if let Command::Apply(a) = command
                && a.check
            {
                let plan = target::plan(&a.plan, default)?;
                let file = a.file.as_deref().expect("clap requires -f with --check");
                let body = read_file(file)?;
                let answer = self::plan::check(client()?, &plan, &body, a.if_version)?;
                if cli.json {
                    output::json(&answer);
                } else {
                    out!("{}", self::plan::check_text(&plan, &answer));
                }
                return Ok(());
            }
            if let Some(mut report) = report::resolve(command, default, env.var("CARDPLAN_CLAIM"))?
            {
                if cli.json {
                    report.rerun.insert(0, "--json".into());
                }
                let api = client()?;
                let token = settings.token.as_deref().expect("a client has a token");
                let local = crate::state::Local::new(env, &settings.server, token)?;
                let reported = report::send(api, &local.card(&report.card), &report)?;
                if cli.json {
                    output::json(match &reported {
                        report::Reported::Sent(v) | report::Reported::Replayed(v) => v,
                    });
                } else {
                    out!("{}", report::text(&reported, report.op, &report.card));
                }
                return match reported {
                    report::Reported::Sent(_) => Ok(()),
                    report::Reported::Replayed(_) => Err(Failure::Replayed),
                };
            }
            let mut get = |path: &str| client()?.get(path);
            let view = match card::view(command, default, &mut get)? {
                Some(view) => Some(view),
                None => match plan::view(command, default, &mut get)? {
                    Some(view) => Some(view),
                    None => match reserve::view(command, default, &mut get)? {
                        Some(view) => Some(view),
                        None => match rows::view(command, default, &mut get)? {
                            Some(view) => Some(view),
                            None => match group::view(command, &mut get)? {
                                Some(view) => Some(view),
                                None => match workflow::view(command, default, &mut get)? {
                                    Some(view) => Some(view),
                                    None => session::view(command, &mut get)?,
                                },
                            },
                        },
                    },
                },
            };
            if let Some(view) = view {
                if cli.json {
                    output::json(&view.json);
                } else {
                    out!("{}", view.text);
                }
                return Ok(());
            }
            if let Some(read) = read(command, default)? {
                let listed = client()?.get(&read.path)?;
                if !listed[read.list].is_array() {
                    return Err(Failure::Local(format!(
                        "{} answered without cardplan's JSON, so this is not cardplan's answer: check the server address",
                        settings.server.as_str()
                    )));
                }
                if cli.json {
                    output::json(&listed);
                } else {
                    out!("{}", read.table(&listed));
                }
                return Ok(());
            }
            let mut editor = EnvEditor(env);
            let edited = match card::prepare_edit(command, default, &mut get, &mut editor)? {
                Some(edited) => Some(edited),
                None => plan::prepare(command, default, &mut get, &mut editor)?,
            };
            let mut prepared = match edited {
                Some(card::Edited::Write(p)) => p,
                Some(card::Edited::Unchanged(what)) => {
                    if cli.json {
                        output::json(&json!({ "changed": false }));
                    } else {
                        outln!("No changes to {what}; nothing was sent");
                    }
                    return Ok(());
                }
                None => prepare(command, default, &mut get)?,
            };
            if cli.json {
                // The rerun prints what the original command would have.
                prepared.write.rerun.insert(0, "--json".into());
            }
            let files = BodyFiles {
                dir: env.body_dir(),
                from_file: prepared.from_file.clone(),
            };
            let response = prepared.send(client()?, &files);
            if let Some(file) = &prepared.edit_file {
                match &response {
                    Ok(_) => crate::editor::remove(file),
                    // The rerun line sends the saved request; the edit is only a copy.
                    Err(Failure::Unknown) => errln!(
                        "Your edit is also kept in {}; delete it once the rerun has answered",
                        file.display()
                    ),
                    Err(_) => errln!(
                        "Your edit is kept in {}: run {} again and copy your changes over, then delete the file",
                        file.display(),
                        prepared.write.command()
                    ),
                }
            }
            let response = response?;
            if cli.json {
                output::json(&response);
            } else {
                outln!("{}", done_line(command, &response, default));
            }
            Ok(())
        }
    }
}

/// The editor EDITOR names.
struct EnvEditor<'a>(&'a Env);

impl card::Editor for EnvEditor<'_> {
    fn ready(&self) -> Result<(), Failure> {
        crate::editor::program(self.0).map(|_| ())
    }

    fn edit(&mut self, original: &Value) -> Result<crate::editor::Saved, Failure> {
        crate::editor::edit(self.0, original)
    }
}

/// A listing: the path to read and the columns it prints.
#[derive(Debug, PartialEq, Eq)]
pub struct Read {
    pub path: String,
    /// The list's key in the answer.
    list: &'static str,
    /// Column header and the JSON pointer of the item's value, in order.
    columns: &'static [(&'static str, &'static str)],
}

impl Read {
    fn table(&self, listed: &Value) -> String {
        let rows: Vec<Vec<String>> = listed[self.list]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                self.columns
                    .iter()
                    .map(
                        |(_, at)| match (*at, item.pointer(at).unwrap_or(&Value::Null)) {
                            // A map of card types, shown as `plan show` does.
                            ("/workflows", map) => plan::workflow_names(map),
                            (_, value) => output::cell(value),
                        },
                    )
                    .collect()
            })
            .collect();
        let headers: Vec<&str> = self.columns.iter().map(|(h, _)| *h).collect();
        output::table(&headers, &rows)
    }
}

/// The listing a read command makes, resolved; `None` for a write.
pub fn read(command: &Command, default: Option<&str>) -> Result<Option<Read>, Failure> {
    let read = match command {
        Command::Plan(PlanCommand::Ls { project }) => {
            let project = target::project(project.as_deref(), default)?;
            Read {
                path: format!("/api/v1/plans?project={project}"),
                list: "plans",
                columns: &[
                    ("PLAN", "/slug"),
                    ("TITLE", "/title"),
                    ("WORKFLOW", "/workflows"),
                    ("STATUS", "/status"),
                    ("OPEN", "/stats/open"),
                    ("READY", "/stats/ready"),
                    ("DECIDE", "/stats/to_decide"),
                    ("WAIT", "/stats/wait"),
                    ("DOING", "/stats/doing"),
                    ("LATER", "/stats/later"),
                    ("DONE", "/stats/done"),
                    ("MERGED", "/stats/merged"),
                    ("UNKNOWN", "/stats/unknown"),
                ],
            }
        }
        Command::Schema(SchemaCommand::Ls { scope, raw }) => {
            let scope = Scope::resolve(scope, default)?;
            Read {
                path: if *raw {
                    format!("{}?raw=1", scope.path())
                } else {
                    scope.path()
                },
                list: "schemas",
                columns: if *raw {
                    &[
                        ("NAME", "/name"),
                        ("KIND", "/kind"),
                        ("VERSION", "/version"),
                    ]
                } else {
                    &[("NAME", "/name"), ("KIND", "/kind")]
                },
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(read))
}

/// `cardplan login`: checks a token against the server, then saves both.
fn login(env: &Env, settings: &Settings) -> Result<(), Failure> {
    // Refuse before the user types a token that could not be sent anyway.
    token_allowed(settings)?;
    let token = read_token()?;
    let client = Client::with_token(&settings.server, token.clone(), settings)?;
    let path = check_and_save(env, settings, token, &client)?;
    outln!(
        "Logged in to {}; credentials saved in {}",
        settings.server.as_str(),
        path.display()
    );
    Ok(())
}

/// Refuses a server that may not carry a token.
fn token_allowed(settings: &Settings) -> Result<(), Failure> {
    Ok(crate::client::token_allowed(&settings.server)?)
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

/// A resolved write, its write id (the one given, checked, or a new one), and the body
/// file it was read from, for a rerun.
#[derive(Debug)]
pub struct Prepared {
    pub write: Write,
    pub write_id: String,
    pub from_file: Option<std::path::PathBuf>,
    /// The file an edit made in the editor is in: removed once the server takes the
    /// write, named otherwise.
    pub edit_file: Option<std::path::PathBuf>,
    /// What the server's answer holds.
    pub expects: Expect,
}

impl Prepared {
    fn new(write: Write, opts: &WriteOpts) -> Result<Prepared, String> {
        Ok(Prepared {
            write,
            write_id: write::write_id(opts.write_id.as_deref())?,
            from_file: None,
            edit_file: None,
            expects: Expect::Object,
        })
    }

    fn send(&self, api: &dyn Api, files: &BodyFiles) -> Result<Value, Failure> {
        write::send(api, &self.write, &self.write_id, files, self.expects)
    }
}

/// A read the resolution of a write needs, such as a version left out.
pub type Get<'a> = dyn FnMut(&str) -> Result<Value, Failure> + 'a;

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value serializes")
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// The write a command makes, resolved; a bare plan slug takes the `default` project.
pub fn prepare(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Prepared, Failure> {
    if let Some(prepared) = card::prepare(command, default, get)? {
        return Ok(prepared);
    }
    if let Some(prepared) = session::prepare(command)? {
        return Ok(prepared);
    }
    if let Some(prepared) = reserve::prepare(command, default)? {
        return Ok(prepared);
    }
    if let Some(prepared) = rows::prepare(command, default, get)? {
        return Ok(prepared);
    }
    if let Some(prepared) = workflow::prepare(command, default, get)? {
        return Ok(prepared);
    }
    if let Some(prepared) = group::prepare(command, default, get)? {
        return Ok(prepared);
    }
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
                content: false,
                media: Media::Json,
            };
            Prepared::new(w, write)?
        }
        Command::Plan(PlanCommand::Add {
            plan,
            title,
            workflows,
            write,
        }) => {
            let p = target::plan(plan, default)?;
            let b = json!({
                "project": p.project, "slug": p.plan, "title": title,
                "workflows": plan::workflows(workflows)?,
            });
            let mut rerun = vec![
                "plan".into(),
                "add".into(),
                p.full(),
                format!("--title={title}"),
            ];
            rerun.extend(workflows.iter().map(|w| format!("--workflow={w}")));
            let w = Write {
                method: Method::Post,
                path: "/api/v1/plans".into(),
                body: body(&b),
                rerun,
                content: false,
                media: Media::Json,
            };
            Prepared::new(w, write)?
        }
        Command::Schema(SchemaCommand::Put {
            name,
            scope,
            file,
            from_file,
            if_version,
            write,
        }) => {
            if !target::valid_name(name) {
                return Err(Failure::Local(format!("`{name}` is not a schema name")));
            }
            // Before the version is read, so a bad id costs no request.
            write::write_id(write.write_id.as_deref())?;
            let scope = Scope::resolve(scope, default)?;
            let body = match (from_file, file) {
                (Some(path), _) => read_body_file(path)?,
                (None, Some(path)) => {
                    let text = read_file(path)?;
                    let definition: Value = serde_json::from_slice(&text)
                        .map_err(|e| format!("{} is not JSON: {e}", path.display()))?;
                    let version = match if_version {
                        Some(v) => *v,
                        None => layer_version(get, &scope, name)?,
                    };
                    body(&json!({"definition": definition, "ifVersion": version}))
                }
                (None, None) => unreachable!("clap requires -f or --from-file"),
            };
            let mut rerun = args(&["schema", "put", name]);
            rerun.push(scope.flag());
            let w = Write {
                method: Method::Put,
                path: format!("{}/{name}", scope.path()),
                body,
                rerun,
                content: true,
                media: Media::Json,
            };
            Prepared {
                from_file: from_file.clone(),
                ..Prepared::new(w, write)?
            }
        }
        Command::Apply(a) => {
            // Before the file is read, so a bad id costs nothing.
            write::write_id(a.write.write_id.as_deref())?;
            let p = target::plan(&a.plan, default)?;
            let body = match (&a.from_file, &a.file) {
                (Some(path), _) => read_body_file(path)?,
                (None, Some(path)) => read_file(path)?,
                (None, None) => unreachable!("clap requires -f or --from-file"),
            };
            Prepared {
                from_file: a.from_file.clone(),
                // An apply's answer lists its changes; one without them is not cardplan's.
                expects: Expect::Changes,
                ..Prepared::new(plan::apply_write(&p, body, a.if_version), &a.write)?
            }
        }
        Command::Plan(PlanCommand::Ls { .. } | PlanCommand::Show { .. })
        | Command::Schema(SchemaCommand::Ls { .. }) => {
            unreachable!("run handles reads first")
        }
        Command::Plan(PlanCommand::Edit(_)) => unreachable!("plan::prepare handles it"),
        Command::Card(_) | Command::Link(_) => unreachable!("card::prepare handles these"),
        Command::Decision(_) | Command::Milestone(_) | Command::Finding(_) => {
            unreachable!("rows::prepare and rows::view handle these")
        }
        Command::Group(_) => unreachable!("group::prepare and group::view handle these"),
        Command::Workflow(_) => unreachable!("workflow::prepare and workflow::view handle these"),
        Command::Inbox { command: Some(_) } => unreachable!("session::prepare handles it"),
        Command::Reserve(_) => unreachable!("reserve::prepare handles it"),
        Command::Login
        | Command::Use { .. }
        | Command::Prompt { .. }
        | Command::Next { .. }
        | Command::Blocked
        | Command::Inbox { command: None }
        | Command::Prime { .. }
        | Command::Status(_)
        | Command::Note { .. }
        | Command::Export { .. }
        | Command::Import(_)
        | Command::Cache(_) => unreachable!("run handles these first"),
    };
    Ok(prepared)
}

/// The layer a schema command names.
#[derive(Debug)]
enum Scope {
    Project(String),
    Plan(PlanRef),
}

impl Scope {
    /// `--plan`, else `--project`, else the default project.
    fn resolve(scope: &SchemaScope, default: Option<&str>) -> Result<Scope, String> {
        match &scope.plan {
            Some(plan) => Ok(Scope::Plan(target::plan(plan, default)?)),
            None => Ok(Scope::Project(target::project(
                scope.project.as_deref(),
                default,
            )?)),
        }
    }

    /// The API path of the layer's schemas.
    fn path(&self) -> String {
        match self {
            Scope::Project(p) => format!("/api/v1/schemas/{p}"),
            Scope::Plan(p) => p.schemas_path(),
        }
    }

    /// The flag that names this layer in a rerun line.
    fn flag(&self) -> String {
        match self {
            Scope::Project(p) => format!("--project={p}"),
            Scope::Plan(p) => format!("--plan={}", p.full()),
        }
    }
}

/// The version of the layer `name` in `scope`, 0 when it has none yet.
fn layer_version(get: &mut Get<'_>, scope: &Scope, name: &str) -> Result<u64, Failure> {
    let listed = get(&format!("{}?raw=1", scope.path()))?;
    let Some(schemas) = listed["schemas"].as_array() else {
        return Err(Failure::Local(
            "the schema listing has no `schemas` list; pass --if-version".into(),
        ));
    };
    match schemas.iter().find(|s| s["name"] == name) {
        None => Ok(0),
        Some(layer) => layer["version"].as_u64().ok_or_else(|| {
            Failure::Local(format!(
                "the schema listing names {name} without a whole-number version; pass --if-version"
            ))
        }),
    }
}

/// The saved request a rerun names with `--from-file`.
pub(crate) fn read_body_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| {
        let message = format!("cannot read {}: {e}", path.display());
        let saved = std::path::absolute(path).is_ok_and(|p| {
            p.parent()
                .is_some_and(|d| d.ends_with(Path::new("cardplan").join("writes")))
        });
        if e.kind() == std::io::ErrorKind::NotFound && saved {
            format!(
                "{message}; the CLI removes its saved request once the server has answered it: if this line already got an answer, the write is settled"
            )
        } else {
            message
        }
    })
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// The line printed after a write succeeds.
fn done_line(command: &Command, response: &Value, default: Option<&str>) -> String {
    if let Some(line) = card::done_line(command, response, default) {
        return line;
    }
    if let Some(line) = reserve::done_line(command, response) {
        return line;
    }
    if let Some(line) = rows::done_line(command, response, default) {
        return line;
    }
    if let Some(line) = workflow::done_line(command, response) {
        return line;
    }
    if let Some(line) = group::done_line(command, response) {
        return line;
    }
    match command {
        Command::Plan(PlanCommand::Ls { .. } | PlanCommand::Show { .. })
        | Command::Schema(SchemaCommand::Ls { .. })
        | Command::Card(_)
        | Command::Link(_)
        | Command::Decision(_)
        | Command::Milestone(_)
        | Command::Finding(_)
        | Command::Group(_)
        | Command::Workflow(_) => {
            unreachable!("run handles reads first, and these lines their own writes")
        }
        Command::Project(_) => format!("Added project {}", output::cell(&response["slug"])),
        Command::Apply(a) => plan::applied_line(&a.plan, response, default),
        Command::Plan(PlanCommand::Edit(e)) => plan::done_line(&e.plan, response, default),
        Command::Plan(_) => format!(
            "Added plan {}/{}",
            output::cell(&response["project"]),
            output::cell(&response["slug"])
        ),
        Command::Schema(SchemaCommand::Put { name, .. }) => {
            let layer = match &response["plan"] {
                Value::Null => String::new(),
                plan => format!(" in plan {}", output::cell(plan)),
            };
            format!(
                "Schema {name}{layer} is at version {}",
                output::cell(&response["version"])
            )
        }
        Command::Inbox { command: Some(_) } => session::done_line(response),
        Command::Reserve(_) => unreachable!("reserve::done_line handles it"),
        Command::Login
        | Command::Use { .. }
        | Command::Prompt { .. }
        | Command::Next { .. }
        | Command::Blocked
        | Command::Inbox { command: None }
        | Command::Prime { .. }
        | Command::Status(_)
        | Command::Note { .. }
        | Command::Export { .. }
        | Command::Import(_)
        | Command::Cache(_) => unreachable!("run handles these first"),
    }
}

mod card;
mod group;
mod import;
mod plan;
mod report;
mod reserve;
mod rows;
mod session;
mod workflow;

#[cfg(test)]
mod tests;
