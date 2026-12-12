//! Where the CLI connects and with what: the server, the token, Cloudflare Access
//! credentials and the default project. Environment variables override the files in the
//! config directory. The CLI's other local state is in `crate::state`.

use reqwest::Url;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// The server's base address, as given (an `http` or `https` URL without a query).
/// Two addresses are the same server when their bases match, trailing `/` aside.
#[derive(Clone, Debug)]
pub struct Server {
    base: String,
    url: Url,
}

impl Server {
    /// Parses a server address. The base may carry a path prefix; a trailing `/` is
    /// dropped.
    pub fn parse(text: &str) -> Result<Server, String> {
        let url = Url::parse(text).map_err(|e| format!("`{text}` is not a URL: {e}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("`{text}` is not an http:// or https:// address"));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(format!("`{text}` names no host"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(format!("`{text}` carries credentials; use a token instead"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(format!("`{text}` has a query or fragment"));
        }
        let base = url.as_str().trim_end_matches('/').to_owned();
        Ok(Server { base, url })
    }

    /// The address as the user writes it back, without a trailing `/`.
    pub fn as_str(&self) -> &str {
        &self.base
    }

    /// The full URL of an API path such as `/api/v1/projects`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Whether the server uses HTTPS.
    pub fn is_https(&self) -> bool {
        self.url.scheme() == "https"
    }

    /// Whether a token may be sent here: any HTTPS server, or plain HTTP on a loopback
    /// address only.
    pub fn may_carry_token(&self) -> bool {
        self.is_https() || self.is_loopback()
    }

    fn is_loopback(&self) -> bool {
        let host = self.url.host_str().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }
}

impl PartialEq for Server {
    fn eq(&self, other: &Server) -> bool {
        self.base == other.base
    }
}

impl Eq for Server {}

/// Cloudflare Access service-token credentials, sent only to HTTPS servers.
#[derive(Clone, PartialEq, Eq)]
pub struct Access {
    pub client_id: String,
    pub client_secret: String,
}

/// What the process was started with: its environment and its config directory.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub vars: BTreeMap<String, String>,
    pub config_dir: Option<PathBuf>,
}

impl Env {
    /// The real environment; the config directory is `$XDG_CONFIG_HOME/cardplan` or
    /// `~/.config/cardplan`.
    pub fn current() -> Env {
        // Variables that are not Unicode are left out: the CLI reads none of them, and
        // `std::env::vars` would panic on them.
        let vars: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        Env::from_vars(vars)
    }

    /// The environment `vars`, with the config directory they name.
    pub fn from_vars(vars: BTreeMap<String, String>) -> Env {
        // A relative XDG_CONFIG_HOME is ignored, as the XDG spec says.
        let config_dir = vars
            .get("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| {
                vars.get("HOME")
                    .map(|h| Path::new(h).join(".config"))
                    .filter(|d| d.is_absolute())
            })
            .map(|d| d.join("cardplan"));
        Env { vars, config_dir }
    }

    /// The private directory content writes keep their request bodies in:
    /// `$XDG_CACHE_HOME/cardplan/writes`, `~/.cache/cardplan/writes`, or, on Windows
    /// without either, `%LOCALAPPDATA%\\cardplan\\writes`.
    pub fn body_dir(&self) -> Option<PathBuf> {
        self.cache_dir().map(|d| d.join("writes"))
    }

    /// The CLI's cache directory: `$XDG_CACHE_HOME/cardplan`, `~/.cache/cardplan`, or,
    /// on Windows without either, `%LOCALAPPDATA%\\cardplan`.
    pub fn cache_dir(&self) -> Option<PathBuf> {
        // A relative XDG_CACHE_HOME is ignored, as the XDG spec says.
        self.vars
            .get("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .or_else(|| {
                self.vars
                    .get("HOME")
                    .map(|h| Path::new(h).join(".cache"))
                    .filter(|d| d.is_absolute())
            })
            .or_else(|| {
                self.vars
                    .get("LOCALAPPDATA")
                    .filter(|_| cfg!(windows))
                    .map(PathBuf::from)
                    .filter(|d| d.is_absolute())
            })
            .map(|d| d.join("cardplan"))
    }

    /// The variable `name`, unless unset or empty.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    fn file(&self, name: &str) -> Option<PathBuf> {
        self.config_dir.as_ref().map(|d| d.join(name))
    }

    /// The saved login, if any.
    pub fn credentials(&self) -> Result<Option<Credentials>, String> {
        let Some(path) = self.file(CREDENTIALS) else {
            return Ok(None);
        };
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
        let field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match (field("server"), field("token")) {
            (Some(server), Some(token)) => Ok(Some(Credentials { server, token })),
            _ => Err(format!(
                "{} must hold `server` and `token`; run `cardplan login` again",
                path.display()
            )),
        }
    }

    /// Saves a login, readable by the user only.
    pub fn save_credentials(&self, credentials: &Credentials) -> Result<PathBuf, String> {
        let body = json!({"server": credentials.server, "token": credentials.token});
        let mut text = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
        text.push('\n');
        self.write_private(CREDENTIALS, &text)
    }

    /// The project `cardplan use` saved, if any.
    pub fn saved_project(&self) -> Result<Option<String>, String> {
        let Some(path) = self.file(CONFIG) else {
            return Ok(None);
        };
        match fs::read_to_string(&path) {
            Ok(text) => Ok(config_project(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    /// Saves the default project.
    pub fn save_project(&self, project: &str) -> Result<PathBuf, String> {
        self.write_private(CONFIG, &format!("project = \"{project}\"\n"))
    }

    /// Writes `text` to the config file `name` with mode 0600, through a temporary file
    /// and a rename so a reader never sees half a file.
    fn write_private(&self, name: &str, text: &str) -> Result<PathBuf, String> {
        let path = self
            .file(name)
            .ok_or("no config directory: set HOME or XDG_CONFIG_HOME")?;
        let dir = path.parent().expect("config files sit in a directory");
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let temp = dir.join(format!(".{name}.{}", std::process::id()));
        // A file left by a crashed process with the same id would block create_new.
        let _ = fs::remove_file(&temp);
        let written = (|| {
            let mut file = private_file(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        written.map_err(|e| {
            let _ = fs::remove_file(&temp);
            format!("cannot write {}: {e}", path.display())
        })?;
        Ok(path)
    }
}

/// Creates `path` new, readable and writable by the user only.
pub fn private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

const CREDENTIALS: &str = "credentials";
const CONFIG: &str = "config.toml";

/// The `project = "…"` line of the config file.
fn config_project(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != "project" {
            return None;
        }
        let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
        Some(value.to_owned())
    })
}

/// A saved login: the server it was made against and its token.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub server: String,
    pub token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("server", &self.server)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Everything a command needs to reach the server.
#[derive(Clone)]
pub struct Settings {
    pub server: Server,
    pub token: Option<String>,
    pub access: Option<Access>,
    pub default_project: Option<String>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("server", &self.server)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("access", &self.access.as_ref().map(|_| "<redacted>"))
            .field("default_project", &self.default_project)
            .finish()
    }
}

impl Settings {
    /// Resolves the settings: `--server`, then `CARDPLAN_SERVER`, then the saved login.
    /// The saved token is used only with the server it was saved for. With no server
    /// anywhere this is an error: the CLI never assumes localhost. The saved login is
    /// read only when the flag and the environment leave something open.
    pub fn resolve(env: &Env, server_flag: Option<&str>) -> Result<Settings, String> {
        Settings::build(env, server_flag, true)
    }

    /// The settings for `cardplan login`: a damaged credentials file cannot stop the
    /// login that replaces it; a readable one names the server when none is given.
    pub fn for_login(env: &Env, server_flag: Option<&str>) -> Result<Settings, String> {
        Settings::build(env, server_flag, false)
    }

    fn build(env: &Env, server_flag: Option<&str>, use_saved: bool) -> Result<Settings, String> {
        let given = server_flag.or_else(|| env.var("CARDPLAN_SERVER"));
        let env_token = env
            .var("CARDPLAN_TOKEN")
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let saved = if use_saved && (given.is_none() || env_token.is_none()) {
            env.credentials()?
        } else if given.is_none() {
            // A login with no server given re-logs into the saved one, if it reads.
            env.credentials().unwrap_or(None)
        } else {
            None
        };
        let text = given
            .or(saved.as_ref().map(|c| c.server.as_str()))
            .ok_or(
                "no server: set CARDPLAN_SERVER, pass --server URL or run `cardplan login --server URL`",
            )?;
        let server = Server::parse(text)?;
        let token = match env_token {
            Some(t) => Some(t.to_owned()),
            None => saved
                .filter(|c| Server::parse(&c.server).is_ok_and(|s| s == server))
                .map(|c| c.token),
        };
        let access = match (
            env.var("CARDPLAN_ACCESS_CLIENT_ID"),
            env.var("CARDPLAN_ACCESS_CLIENT_SECRET"),
        ) {
            (Some(id), Some(secret)) => Some(Access {
                client_id: id.to_owned(),
                client_secret: secret.to_owned(),
            }),
            (None, None) => None,
            _ => {
                return Err(
                    "set both CARDPLAN_ACCESS_CLIENT_ID and CARDPLAN_ACCESS_CLIENT_SECRET, or neither"
                        .into(),
                );
            }
        };
        let default_project = match env.var("CARDPLAN_PROJECT") {
            Some(p) => Some(p.to_owned()),
            // Login never uses it, so an unreadable config.toml cannot stop a login.
            None if use_saved => env.saved_project()?,
            None => None,
        };
        Ok(Settings {
            server,
            token,
            access,
            default_project,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)], dir: Option<&Path>) -> Env {
        Env {
            vars: vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            config_dir: dir.map(Path::to_path_buf),
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cardplan-settings-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn without_a_server_anywhere_the_cli_refuses() {
        let err = Settings::resolve(&env(&[], None), None).unwrap_err();
        assert!(err.contains("CARDPLAN_SERVER"), "{err}");
    }

    #[test]
    fn the_flag_wins_over_the_environment_which_wins_over_the_login() {
        let dir = temp_dir("order");
        let e = env(&[("CARDPLAN_SERVER", "https://env.example")], Some(&dir));
        e.save_credentials(&Credentials {
            server: "https://saved.example".into(),
            token: "saved".into(),
        })
        .unwrap();
        let s = Settings::resolve(&e, Some("https://flag.example/")).unwrap();
        assert_eq!(s.server.as_str(), "https://flag.example");
        assert_eq!(
            Settings::resolve(&e, None).unwrap().server.as_str(),
            "https://env.example"
        );
        let bare = env(&[], Some(&dir));
        let s = Settings::resolve(&bare, None).unwrap();
        assert_eq!(s.server.as_str(), "https://saved.example");
        assert_eq!(s.token.as_deref(), Some("saved"));
    }

    #[test]
    fn a_saved_token_goes_only_to_the_server_it_was_saved_for() {
        let dir = temp_dir("token");
        let e = env(&[], Some(&dir));
        e.save_credentials(&Credentials {
            server: "https://saved.example/".into(),
            token: "saved".into(),
        })
        .unwrap();
        let other = Settings::resolve(&e, Some("https://other.example")).unwrap();
        assert_eq!(other.token, None);
        let same = Settings::resolve(&e, Some("https://saved.example")).unwrap();
        assert_eq!(same.token.as_deref(), Some("saved"));
        let env_token = env(&[("CARDPLAN_TOKEN", "t")], Some(&dir));
        let s = Settings::resolve(&env_token, Some("https://other.example")).unwrap();
        assert_eq!(s.token.as_deref(), Some("t"));
    }

    #[cfg(unix)]
    #[test]
    fn saved_files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("mode");
        let e = env(&[], Some(&dir));
        let path = e
            .save_credentials(&Credentials {
                server: "https://a.example".into(),
                token: "t".into(),
            })
            .unwrap();
        let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn tokens_go_over_https_or_to_loopback_only() {
        for ok in [
            "https://plan.example",
            "http://localhost:8080",
            "http://127.0.0.1:3000",
            "http://127.9.9.9",
            "http://[::1]:3000",
        ] {
            assert!(Server::parse(ok).unwrap().may_carry_token(), "{ok}");
        }
        for bad in [
            "http://plan.example",
            "http://10.0.0.1",
            "http://localhost.example",
        ] {
            assert!(!Server::parse(bad).unwrap().may_carry_token(), "{bad}");
        }
    }

    #[test]
    fn server_addresses_are_plain_http_urls() {
        for bad in [
            "plan.example",
            "ftp://plan.example",
            "https://u:p@plan.example",
            "https://plan.example/?a=1",
            "https://plan.example/#x",
        ] {
            assert!(Server::parse(bad).is_err(), "{bad}");
        }
        let s = Server::parse("https://plan.example/cardplan/").unwrap();
        assert_eq!(
            s.url("/api/v1/projects"),
            "https://plan.example/cardplan/api/v1/projects"
        );
    }

    #[test]
    fn the_default_project_comes_from_the_environment_then_the_config_file() {
        let dir = temp_dir("project");
        let e = env(&[("CARDPLAN_SERVER", "https://a.example")], Some(&dir));
        assert_eq!(Settings::resolve(&e, None).unwrap().default_project, None);
        e.save_project("demo").unwrap();
        assert_eq!(
            Settings::resolve(&e, None)
                .unwrap()
                .default_project
                .as_deref(),
            Some("demo")
        );
        let over = env(
            &[
                ("CARDPLAN_SERVER", "https://a.example"),
                ("CARDPLAN_PROJECT", "other"),
            ],
            Some(&dir),
        );
        assert_eq!(
            Settings::resolve(&over, None)
                .unwrap()
                .default_project
                .as_deref(),
            Some("other")
        );
    }

    #[test]
    fn a_damaged_login_does_not_stop_the_login_that_replaces_it() {
        let dir = temp_dir("damaged");
        fs::write(dir.join(CREDENTIALS), "{").unwrap();
        let e = env(&[], Some(&dir));
        assert!(Settings::resolve(&e, Some("https://a.example")).is_err());
        let s = Settings::for_login(&e, Some("https://a.example")).unwrap();
        assert_eq!(s.server.as_str(), "https://a.example");
        let full = env(
            &[
                ("CARDPLAN_SERVER", "https://a.example"),
                ("CARDPLAN_TOKEN", "t"),
            ],
            Some(&dir),
        );
        assert!(
            Settings::resolve(&full, None).is_ok(),
            "the file is not needed"
        );
    }

    #[test]
    fn a_trailing_slash_does_not_make_another_server() {
        assert_eq!(
            Server::parse("https://h.example/cardplan/").unwrap(),
            Server::parse("https://h.example/cardplan").unwrap()
        );
    }

    #[test]
    fn half_an_access_credential_is_refused() {
        let e = env(
            &[
                ("CARDPLAN_SERVER", "https://a.example"),
                ("CARDPLAN_ACCESS_CLIENT_ID", "id"),
            ],
            None,
        );
        assert!(
            Settings::resolve(&e, None)
                .unwrap_err()
                .contains("CARDPLAN_ACCESS_CLIENT_SECRET")
        );
    }

    #[test]
    fn debug_output_hides_secrets() {
        let e = env(
            &[
                ("CARDPLAN_SERVER", "https://a.example"),
                ("CARDPLAN_TOKEN", "tok-secret"),
                ("CARDPLAN_ACCESS_CLIENT_ID", "id"),
                ("CARDPLAN_ACCESS_CLIENT_SECRET", "acc-secret"),
            ],
            None,
        );
        let shown = format!("{:?}", Settings::resolve(&e, None).unwrap());
        assert!(
            !shown.contains("tok-secret") && !shown.contains("acc-secret"),
            "{shown}"
        );
    }

    #[test]
    fn a_relative_or_empty_home_names_no_config_directory() {
        let dir = |vars: &[(&str, &str)]| {
            Env::from_vars(
                vars.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            )
            .config_dir
        };
        assert_eq!(dir(&[("HOME", "")]), None);
        assert_eq!(dir(&[("HOME", "rel")]), None);
        assert_eq!(
            dir(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "cfg")]),
            Some(PathBuf::from("/h/.config/cardplan"))
        );
        assert_eq!(
            dir(&[("XDG_CONFIG_HOME", "/x")]),
            Some(PathBuf::from("/x/cardplan"))
        );
    }

    #[test]
    fn a_token_from_the_environment_is_trimmed() {
        let e = env(
            &[
                ("CARDPLAN_SERVER", "https://a.example"),
                ("CARDPLAN_TOKEN", "tok\n"),
            ],
            None,
        );
        assert_eq!(
            Settings::resolve(&e, None).unwrap().token.as_deref(),
            Some("tok")
        );
    }

    #[test]
    fn a_login_without_a_server_reuses_the_saved_one() {
        let dir = temp_dir("relogin");
        let e = env(&[], Some(&dir));
        e.save_credentials(&Credentials {
            server: "https://saved.example".into(),
            token: "old".into(),
        })
        .unwrap();
        let s = Settings::for_login(&e, None).unwrap();
        assert_eq!(s.server.as_str(), "https://saved.example");
    }

    #[test]
    fn request_bodies_go_under_the_cache_directory() {
        let at = |vars: &[(&str, &str)]| Env::from_vars(env(vars, None).vars).body_dir();
        assert_eq!(
            at(&[("XDG_CACHE_HOME", "/c"), ("HOME", "/h")]),
            Some(PathBuf::from("/c/cardplan/writes"))
        );
        assert_eq!(
            at(&[("XDG_CACHE_HOME", "rel"), ("HOME", "/h")]),
            Some(PathBuf::from("/h/.cache/cardplan/writes"))
        );
        assert_eq!(at(&[("HOME", "rel")]), None);
        // LOCALAPPDATA counts on Windows only, when neither of the others is set.
        let local = r"C:\Users\u\AppData\Local";
        let expected = cfg!(windows).then(|| Path::new(local).join("cardplan").join("writes"));
        assert_eq!(at(&[("LOCALAPPDATA", local)]), expected);
    }
}
