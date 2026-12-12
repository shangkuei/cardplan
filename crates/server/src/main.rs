use cardplan_server::api;
use cardplan_server::app::plugins;
use cardplan_server::app::prime::PublicUrl;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::token;
use cardplan_server::app::write::App;
use cardplan_server::store::{AdminStore, Reads, SqliteStore, StoreError};
use std::future::IntoFuture;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str =
    "usage: cardplan-server serve [--config FILE] [--db PATH] [--listen ADDR] [--public-url URL]
       cardplan-server migrate --db PATH
       cardplan-server token bootstrap --db PATH [--actor NAME]";

/// How long open connections may take to finish once a stop signal arrives.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a command waits for the database lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// What `serve` was given as flags; [`settings`] fills the rest from the config file.
#[derive(Debug, Default, PartialEq, Eq)]
struct ServeArgs {
    config: Option<PathBuf>,
    db: Option<String>,
    listen: Option<String>,
    public_url: Option<String>,
}

/// What `serve` runs with.
#[derive(Debug, PartialEq, Eq)]
struct Settings {
    db: PathBuf,
    listen: String,
    public_url: Option<PublicUrl>,
}

/// The keys a config file may set; each is the flag of the same name with `_` for `-`.
const CONFIG_KEYS: [&str; 3] = ["db", "listen", "public_url"];

/// The serve settings: each flag wins over the config file's key of the same name. A
/// relative `db` in the config file is taken from the file's directory. Secrets are not
/// read from the file: the server takes its secret from the environment only.
fn settings(
    args: ServeArgs,
    read: impl Fn(&Path) -> std::io::Result<String>,
) -> Result<Settings, String> {
    let mut file = ServeArgs::default();
    if args
        .config
        .as_deref()
        .is_some_and(|p| p.as_os_str().to_string_lossy().trim().is_empty())
    {
        return Err("--config must not be empty".to_string());
    }
    if let Some(path) = &args.config {
        let shown = path.display();
        let text = read(path).map_err(|e| format!("cannot read config file {shown}: {e}"))?;
        // The error names only where the file breaks: its text could hold a secret
        // someone put there by mistake.
        let table: toml::Table = toml::from_str(&text).map_err(|e| {
            let at = e.span().map(|span| {
                let line = text.as_bytes()[..span.start.min(text.len())]
                    .iter()
                    .filter(|b| **b == b'\n')
                    .count()
                    + 1;
                format!(" line {line}:")
            });
            format!(
                "config file {shown}:{} {}",
                at.unwrap_or_default(),
                e.message().lines().next().unwrap_or("not TOML")
            )
        })?;
        // In a file that parses, a secret is named first, whatever else is wrong there.
        if table.contains_key("secret") {
            return Err(format!(
                "config file {shown}: the secret is read from {} only, never from a file",
                cardplan_server::app::secret::SECRET_ENV
            ));
        }
        for (key, value) in table {
            let slot = match key.as_str() {
                "db" => &mut file.db,
                "listen" => &mut file.listen,
                "public_url" => &mut file.public_url,
                _ => {
                    return Err(format!(
                        "config file {shown}: unknown key {}; it may set {}",
                        key.escape_debug(),
                        CONFIG_KEYS.join(", ")
                    ));
                }
            };
            let toml::Value::String(value) = value else {
                return Err(format!("config file {shown}: {key} must be a string"));
            };
            if let Some(problem) = blank(&value) {
                return Err(format!("config file {shown}: {key} {problem}"));
            }
            *slot = Some(value);
        }
        // The file's URL is checked even when a flag overrides it, as its other values are.
        if file
            .public_url
            .as_deref()
            .is_some_and(|raw| PublicUrl::parse(raw).is_none())
        {
            return Err(format!("config file {shown}: {PUBLIC_URL_RULE}"));
        }
        if let (Some(db), Some(dir)) = (&file.db, path.parent())
            && Path::new(db).is_relative()
        {
            file.db = Some(dir.join(db).to_string_lossy().into_owned());
        }
    }
    for (flag, value) in [
        ("--db", &args.db),
        ("--listen", &args.listen),
        ("--public-url", &args.public_url),
    ] {
        if let Some(problem) = value.as_deref().and_then(blank) {
            return Err(format!("{flag} {problem}"));
        }
    }
    let db = args
        .db
        .or(file.db)
        .ok_or("--db (or db in the config file) is required")?;
    let listen = args
        .listen
        .or(file.listen)
        .ok_or("--listen (or listen in the config file) is required")?;
    let public_url = args
        .public_url
        .or(file.public_url)
        .map(|raw| PublicUrl::parse(&raw).ok_or(PUBLIC_URL_RULE))
        .transpose()?;
    Ok(Settings {
        db: PathBuf::from(db),
        listen,
        public_url,
    })
}

/// Why a setting's value is refused for its spaces, if it is: a value that is blank, or
/// that starts or ends with whitespace, would only fail later and less clearly.
fn blank(value: &str) -> Option<&'static str> {
    if value.trim().is_empty() {
        Some("must not be empty")
    } else if value.trim() != value {
        Some("must not start or end with whitespace")
    } else {
        None
    }
}

/// What a public URL must look like.
const PUBLIC_URL_RULE: &str = "the public URL (--public-url or public_url in the config file) must be an http:// or https:// URL whose host is dot-separated labels of letters, digits and hyphens (none starting or ending with a hyphen) or an IPv6 address in brackets, with an optional port from 1 to 65535, `%` only before two hex digits, and no spaces, non-ASCII or any of ?#@\"<>\\^`{|}";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Serve(ServeArgs),
    Migrate { db: PathBuf },
    Bootstrap { db: PathBuf, actor: String },
}

fn parse(args: &[String]) -> Result<Command, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (command, flags) = match words.as_slice() {
        [] | ["--version"] => return Ok(Command::Version),
        ["serve", rest @ ..] => ("serve", rest),
        ["migrate", rest @ ..] => ("migrate", rest),
        ["token", "bootstrap", rest @ ..] => ("bootstrap", rest),
        _ => return Err("unknown command".into()),
    };
    let (mut db, mut actor, mut listen, mut public_url, mut config) =
        (None, None, None, None, None);
    let mut it = flags.iter();
    while let Some(flag) = it.next() {
        let slot = match (*flag, command) {
            ("--db", _) => &mut db,
            ("--actor", "bootstrap") => &mut actor,
            ("--listen", "serve") => &mut listen,
            ("--public-url", "serve") => &mut public_url,
            ("--config", "serve") => &mut config,
            _ => return Err(format!("unknown option {flag}")),
        };
        let value = it
            .next()
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| format!("{flag} needs a value"))?;
        if slot.replace(value.to_string()).is_some() {
            return Err(format!("{flag} given twice"));
        }
    }
    if command == "serve" {
        return Ok(Command::Serve(ServeArgs {
            config: config.map(PathBuf::from),
            db,
            listen,
            public_url,
        }));
    }
    let db = PathBuf::from(db.ok_or("--db is required")?);
    Ok(match command {
        "migrate" => Command::Migrate { db },
        _ => {
            let actor = actor.unwrap_or_else(|| "owner".into());
            let actor = token::actor_name(&actor).ok_or_else(|| {
                format!(
                    "--actor must be 1 to {} letters, digits, spaces or ASCII symbols",
                    token::MAX_ACTOR_CHARS
                )
            })?;
            Command::Bootstrap {
                db,
                actor: actor.to_owned(),
            }
        }
    })
}

/// An existing database, so a mistyped path is not created empty.
fn existing(db: &Path) -> Result<(), StoreError> {
    if db.is_file() {
        Ok(())
    } else {
        Err(StoreError::Internal(format!(
            "{} does not exist; run migrate first",
            db.display()
        )))
    }
}

/// A future that resolves on SIGINT (Ctrl-C) or SIGTERM. The handlers are installed
/// before it returns, so a signal sent right after is caught.
#[cfg(unix)]
fn shutdown() -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = int.recv() => {}
            _ = term.recv() => {}
        }
        Ok(())
    })
}

/// A future that resolves on Ctrl-C. Off Unix the handler is installed when the future
/// is first polled, so a Ctrl-C sent right after "ready" may still end the process.
#[cfg(not(unix))]
fn shutdown() -> std::io::Result<impl std::future::Future<Output = std::io::Result<()>>> {
    Ok(tokio::signal::ctrl_c())
}

/// Serves the API until a stop signal.
async fn serve(settings: Settings) -> Result<(), Box<dyn std::error::Error>> {
    let Settings {
        db,
        listen,
        public_url,
    } = settings;
    // The secret comes before the database: without it the server does not start.
    let secret = Secret::from_env()?;
    existing(&db)?;
    let store = SqliteStore::open(&db, BUSY_TIMEOUT).await?;
    // Plugins named like a stored data schema or field stop the start.
    let registry = plugins::registry(&store.read().await?, plugins::enabled()).await?;
    let relative = public_url.is_none();
    let app = App::with_registry(store, secret, registry).with_public_url(public_url);
    let app = Arc::new(app);
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    let stop = shutdown()?;
    let (stopping_tx, mut stopping_rx) = tokio::sync::oneshot::channel();
    eprintln!(
        "cardplan-server ready on {} with {}",
        listener.local_addr()?,
        db.display()
    );
    if relative {
        eprintln!("cardplan-server: no public URL; page links in prompts are paths only");
    }
    let serve = axum::serve(listener, api::router(app))
        .with_graceful_shutdown(async move {
            let _ = stopping_tx.send(stop.await);
        })
        .into_future();
    tokio::pin!(serve);
    let (stopping, served) = tokio::select! {
        biased;
        stopping = &mut stopping_rx => (stopping.ok(), None),
        // A signal sent in the same poll that ended serving is still seen.
        served = &mut serve => (stopping_rx.try_recv().ok(), Some(served)),
    };
    let served = match served {
        Some(served) => Some(served),
        // Open connections get a while to finish; the rest are dropped.
        None => match tokio::time::timeout(DRAIN_TIMEOUT, &mut serve).await {
            Ok(served) => Some(served),
            Err(_) => {
                eprintln!("cardplan-server: dropped connections still open at shutdown");
                None
            }
        },
    };
    if let Some(served) = served {
        served?;
    }
    // A failed signal handler stops the server too, but is not a clean stop.
    if let Some(Err(e)) = stopping {
        return Err(e.into());
    }
    Ok(())
}

/// A command ready to run: `serve` with its settings resolved.
enum Ready {
    Serve(Settings),
    Other(Command),
}

/// Resolves the serve settings, reading the config file if one is named, so that a
/// missing or bad setting is a usage error like a bad flag.
fn ready(command: Command) -> Result<Ready, String> {
    Ok(match command {
        Command::Serve(args) => Ready::Serve(settings(args, |p| std::fs::read_to_string(p))?),
        other => Ready::Other(other),
    })
}

async fn run(command: Ready) -> Result<(), Box<dyn std::error::Error>> {
    let command = match command {
        Ready::Serve(settings) => return serve(settings).await,
        Ready::Other(command) => command,
    };
    match command {
        Command::Version => println!("cardplan-server {}", cardplan_core::VERSION),
        // Resolved into `Ready::Serve` by `ready`.
        Command::Serve(_) => return Err("serve settings were not resolved".into()),
        Command::Migrate { db } => {
            let store = SqliteStore::open(&db, BUSY_TIMEOUT).await?;
            if store.migrate().await? {
                eprintln!("migrated; the derived index still needs a rebuild");
            }
        }
        Command::Bootstrap { db, actor } => {
            existing(&db)?;
            let store = SqliteStore::open(&db, BUSY_TIMEOUT).await?;
            let issued = token::bootstrap(&store, &actor).await?;
            eprintln!("owner token {} created; it is shown only once", issued.id);
            println!("{}", issued.token);
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args).and_then(ready) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cardplan-server: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(words: &[&str]) -> Result<Command, String> {
        parse(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    fn serve(words: &[&str]) -> ServeArgs {
        let mut all = vec!["serve"];
        all.extend_from_slice(words);
        match parse_words(&all) {
            Ok(Command::Serve(args)) => args,
            other => panic!("{other:?}"),
        }
    }

    /// The settings for flags `words`, with `file` as the text of any config file.
    fn settings_of(words: &[&str], file: &str) -> Result<Settings, String> {
        let file = file.to_owned();
        settings(serve(words), move |_| Ok(file.clone()))
    }

    #[test]
    fn parses_commands_and_rejects_the_rest() {
        assert_eq!(parse_words(&[]), Ok(Command::Version));
        assert_eq!(
            serve(&["--listen", "0.0.0.0:9000", "--db", "a.db"]),
            ServeArgs {
                db: Some("a.db".into()),
                listen: Some("0.0.0.0:9000".into()),
                ..ServeArgs::default()
            }
        );
        assert_eq!(
            serve(&["--config", "/etc/c.toml", "--public-url", "https://x"]),
            ServeArgs {
                config: Some("/etc/c.toml".into()),
                public_url: Some("https://x".into()),
                ..ServeArgs::default()
            }
        );
        assert_eq!(
            parse_words(&["migrate", "--db", "a.db"]),
            Ok(Command::Migrate { db: "a.db".into() })
        );
        assert_eq!(
            parse_words(&["token", "bootstrap", "--db", "a.db"]),
            Ok(Command::Bootstrap {
                db: "a.db".into(),
                actor: "owner".into()
            })
        );
        assert_eq!(
            parse_words(&["token", "bootstrap", "--actor", "me", "--db", "a.db"]),
            Ok(Command::Bootstrap {
                db: "a.db".into(),
                actor: "me".into()
            })
        );
        for bad in [
            &["serve", "--db", "a", "--actor", "me"][..],
            &["listen"],
            &["migrate"],
            &["migrate", "--db"],
            &["migrate", "--db", "--actor"],
            &["migrate", "--db", "a", "--db", "b"],
            &["migrate", "--db", "a", "--actor", "me"],
            &["migrate", "--db", "a", "--listen", "x"],
            &["migrate", "--db", "a", "--config", "c.toml"],
            &["serve", "--db", "a", "--listen"],
            &["serve", "--config", "a", "--config", "b"],
            &["token", "bootstrap", "--token", "x"],
            &["migrate", "--db", "a", "--public-url", "https://x"],
            &["token", "bootstrap", "--db", "a", "--actor", " "],
            &["token"],
        ] {
            assert!(parse_words(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn flags_alone_need_a_db_and_an_address() {
        assert_eq!(
            settings_of(
                &[
                    "--listen",
                    "x:1",
                    "--db",
                    "a.db",
                    "--public-url",
                    "https://plan.example.com/"
                ],
                ""
            ),
            Ok(Settings {
                db: "a.db".into(),
                listen: "x:1".into(),
                public_url: PublicUrl::parse("https://plan.example.com"),
            })
        );
        assert!(settings_of(&[], "").is_err());
        assert!(settings_of(&["--db", "a"], "").is_err());
        assert!(settings_of(&["--listen", "x:1"], "").is_err());
        let bad = settings_of(
            &[
                "--db",
                "a",
                "--listen",
                "x",
                "--public-url",
                "plan.example.com",
            ],
            "",
        );
        assert!(bad.unwrap_err().contains("--public-url"));
    }

    #[test]
    fn the_config_file_fills_what_the_flags_leave_out() {
        let file = r#"
            db = "/var/lib/cardplan/plan.db"
            listen = "127.0.0.1:9000"
            public_url = "https://plan.example.com"
        "#;
        assert_eq!(
            settings_of(&["--config", "/etc/cardplan.toml"], file),
            Ok(Settings {
                db: "/var/lib/cardplan/plan.db".into(),
                listen: "127.0.0.1:9000".into(),
                public_url: PublicUrl::parse("https://plan.example.com"),
            })
        );
        // Flags win, key by key.
        let mixed = settings_of(
            &["--config", "/etc/cardplan.toml", "--listen", "0.0.0.0:1"],
            file,
        )
        .unwrap();
        assert_eq!(
            (mixed.listen.as_str(), mixed.db.to_str()),
            ("0.0.0.0:1", Some("/var/lib/cardplan/plan.db"))
        );
        let url = settings_of(
            &[
                "--config",
                "c.toml",
                "--public-url",
                "https://flag.example.com",
            ],
            file,
        );
        assert_eq!(
            url.unwrap().public_url,
            PublicUrl::parse("https://flag.example.com")
        );
        // A relative db is taken from the file's directory; a flag's from where it runs.
        let relative = r#"db = "plan.db"
listen = "x:1""#;
        let from_file = settings_of(&["--config", "/etc/cardplan/c.toml"], relative);
        assert_eq!(
            from_file.unwrap().db,
            PathBuf::from("/etc/cardplan/plan.db")
        );
        let beside = settings_of(&["--config", "c.toml"], relative);
        assert_eq!(beside.unwrap().db, PathBuf::from("plan.db"));
        let from_flag = settings_of(&["--config", "/etc/c.toml", "--db", "here.db"], relative);
        assert_eq!(from_flag.unwrap().db, PathBuf::from("here.db"));
    }

    #[test]
    fn the_config_file_holds_only_its_keys_and_never_the_secret() {
        let at = &["--config", "c.toml"][..];
        let secret = settings_of(at, "secret = \"s\"").unwrap_err();
        assert!(secret.contains("CARDPLAN_SECRET"), "{secret}");
        let unknown = settings_of(at, "port = \"1\"").unwrap_err();
        assert!(unknown.contains("unknown key port"), "{unknown}");
        let typed = settings_of(at, "listen = 9000").unwrap_err();
        assert!(typed.contains("listen must be a string"), "{typed}");
        let broken = settings_of(at, "db = ").unwrap_err();
        assert!(broken.contains("c.toml"), "{broken}");
        let url = settings_of(at, "db = \"a\"\nlisten = \"x\"\npublic_url = \"ftp://x\"");
        assert!(url.unwrap_err().contains("public_url"));
        // A bad URL in the file stops the start even when the flag overrides it.
        let overridden = &["--config", "c.toml", "--public-url", "https://ok.example"][..];
        let url = settings_of(
            overridden,
            "db = \"a\"\nlisten = \"x\"\npublic_url = \"ftp://x\"",
        );
        assert!(url.unwrap_err().starts_with("config file c.toml: "));
        // The secret is named before any other problem in the file.
        let first = settings_of(at, "db = 5\napi = \"k\"\nsecret = \"s\"").unwrap_err();
        assert!(first.contains("CARDPLAN_SECRET"), "{first}");
        // An unknown key reaches the terminal escaped.
        let escaped = settings_of(at, "\"a\\u001b[2J\" = \"x\"").unwrap_err();
        assert!(!escaped.contains('\u{1b}'), "{escaped}");
        assert!(escaped.contains("unknown key a\\u{1b}[2J"), "{escaped}");
        // A broken file is reported by line, without echoing its text.
        let leaked = settings_of(at, "listen = \"x\"\nsecret = \"s3cr3t").unwrap_err();
        assert!(leaked.contains("line 2"), "{leaked}");
        assert!(!leaked.contains("s3cr3t"), "{leaked}");
        for empty in ["db = \"\"", "listen = \" \""] {
            let err = settings_of(at, empty).unwrap_err();
            assert!(err.contains("must not be empty"), "{err}");
        }
        let err = settings_of(&["--db", "", "--listen", "x"], "").unwrap_err();
        assert!(err.contains("--db must not be empty"), "{err}");
        let err = settings_of(&["--config", " "], "").unwrap_err();
        assert!(err.contains("--config must not be empty"), "{err}");
        let err = settings_of(at, "listen = \"127.0.0.1:1 \"").unwrap_err();
        assert!(
            err.contains("listen must not start or end with whitespace"),
            "{err}"
        );
        for (args, says) in [
            (
                &["--db", "a", "--listen", " "][..],
                "--listen must not be empty",
            ),
            (
                &["--db", "a", "--listen", "x", "--public-url", ""],
                "--public-url must not be empty",
            ),
        ] {
            let err = settings_of(args, "").unwrap_err();
            assert!(err.contains(says), "{err}");
        }
        for (file, says) in [
            ("db = 1", "db must be a string"),
            ("public_url = true", "public_url must be a string"),
            (
                "public_url = \" https://x\"",
                "public_url must not start or end with whitespace",
            ),
        ] {
            let err = settings_of(at, file).unwrap_err();
            assert!(err.contains(says), "{err}");
        }
        let err = settings_of(&["--db", " a", "--listen", "x"], "").unwrap_err();
        assert!(
            err.contains("--db must not start or end with whitespace"),
            "{err}"
        );
        let missing = settings(serve(at), |_| Err(std::io::ErrorKind::NotFound.into()));
        assert!(
            missing
                .unwrap_err()
                .contains("cannot read config file c.toml")
        );
    }
}
