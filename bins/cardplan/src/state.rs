//! The CLI's local state: one file per card, behind one lock.
//!
//! A card's state file is
//! `<cache>/cardplan/state/<server>/<token fingerprint>/<project>/<CODE>/<session>.json`,
//! mode 0600, next to its lock file `<session>.lock`. The token fingerprint is the first
//! 16 hex digits of the token's SHA-256, so another token is another state and a request
//! is never sent again under another identity; the token itself is never stored. The
//! session is `CARDPLAN_SESSION`, or `default`.
//!
//! A state file holds the claim id, the latest version of each key, the plan's workflow
//! and at most one pending write. Every read, comparison and update happens inside the
//! card's lock, and the file is written whole to a temporary file and renamed into place.

use crate::settings::{Env, Server, private_file};
use crate::target::CardRef;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The session name when `CARDPLAN_SESSION` is not set.
pub const DEFAULT_SESSION: &str = "default";

/// The longest session name.
const MAX_SESSION_CHARS: usize = 64;

/// A write sent but not yet answered for sure: a status or note write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub write_id: String,
    pub method: String,
    /// The API path, query included.
    pub path: String,
    /// The body as sent.
    pub body: String,
    /// What the write was, for people: `{op, to, pr, note, todo, ask}`.
    pub summary: Value,
}

impl Pending {
    fn to_json(&self) -> Value {
        json!({
            "writeId": self.write_id,
            "method": self.method,
            "path": self.path,
            "body": self.body,
            "summary": self.summary,
        })
    }

    fn from_json(value: &Value) -> Option<Pending> {
        let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
        Some(Pending {
            write_id: text("writeId")?,
            method: text("method")?,
            path: text("path")?,
            body: text("body")?,
            summary: value.get("summary")?.clone(),
        })
    }
}

/// What the CLI keeps about one card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardState {
    pub claim_id: Option<String>,
    /// The latest version seen of each key (`title` and each schema).
    pub versions: BTreeMap<String, u64>,
    /// The workflow of the card's plan, as prime names it.
    pub workflow: Option<String>,
    pub pending: Option<Pending>,
}

/// A key the server answered with a lower version than the one kept: server versions
/// only move forward, so its data was likely reset or rolled back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Behind {
    pub key: String,
    pub kept: u64,
    pub answered: u64,
}

impl CardState {
    /// Takes `versions` in key by key: a version only moves forward, and a key the
    /// answer leaves out keeps its value. Answers the keys answered lower than kept.
    pub fn merge_versions(&mut self, versions: &Map<String, Value>) -> Vec<Behind> {
        let mut behind = Vec::new();
        for (key, value) in versions {
            if let Some(v) = value.as_u64() {
                let kept = self.versions.entry(key.clone()).or_insert(v);
                if v < *kept {
                    behind.push(Behind {
                        key: key.clone(),
                        kept: *kept,
                        answered: v,
                    });
                }
                *kept = (*kept).max(v);
            }
        }
        behind
    }

    fn to_json(&self) -> Value {
        json!({
            "claimId": self.claim_id,
            "versions": self.versions,
            "workflow": self.workflow,
            "pending": self.pending.as_ref().map(Pending::to_json),
        })
    }

    fn from_json(value: &Value) -> Result<CardState, String> {
        let bad = || "the file does not hold a card's state".to_owned();
        let obj = value.as_object().ok_or_else(bad)?;
        let text = |key: &str| -> Result<Option<String>, String> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(bad()),
            }
        };
        let mut versions = BTreeMap::new();
        if let Some(found) = obj.get("versions") {
            for (key, v) in found.as_object().ok_or_else(bad)? {
                versions.insert(key.clone(), v.as_u64().ok_or_else(bad)?);
            }
        }
        let pending = match obj.get("pending") {
            None | Some(Value::Null) => None,
            Some(p) => Some(Pending::from_json(p).ok_or_else(bad)?),
        };
        Ok(CardState {
            claim_id: text("claimId")?,
            versions,
            workflow: text("workflow")?,
            pending,
        })
    }
}

/// The session name: `CARDPLAN_SESSION`, or `default`. 1 to 64 lowercase ASCII
/// letters, digits, `-`, `_` or `.`, not starting with `.`, since it names a file:
/// lowercase only, so two sessions never share a file on a filesystem that ignores
/// case, and never a name Windows keeps for a device (`con`, `nul.x`, `com1`).
pub fn session(env: &Env) -> Result<String, String> {
    let Some(name) = env.var("CARDPLAN_SESSION") else {
        return Ok(DEFAULT_SESSION.to_owned());
    };
    let device = is_device(name);
    let ok = (1..=MAX_SESSION_CHARS).contains(&name.len())
        && !name.starts_with('.')
        && !device
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        });
    if ok {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "CARDPLAN_SESSION=`{name}` is not a session name (1 to 64 lowercase ASCII letters, digits, - _ ., not starting with . and not a Windows device name such as con or nul)"
        ))
    }
}

/// Whether Windows keeps `name` for a device (`con`, `NUL.txt`, `com1`), whatever its
/// case and extension. `com10` is an ordinary name.
fn is_device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// A project slug or card code as a directory name: as is, or with `_` after a
/// Windows device name. Neither slugs nor codes hold `_`, so no two names meet.
fn dir_name(name: &str) -> String {
    if is_device(name) {
        format!("{name}_")
    } else {
        name.to_owned()
    }
}

/// The first 16 hex digits of the token's SHA-256.
pub fn fingerprint(token: &str) -> String {
    sha256_prefix(token)
}

/// The first 16 hex digits of `text`'s SHA-256.
fn sha256_prefix(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The longest server directory name kept whole; longer ones are cut and end with a
/// hash, well inside the 255 bytes a file name may have.
const MAX_SERVER_DIR: usize = 100;

/// `server` as one directory name: lowercase ASCII letters, digits, `.` and `-` kept,
/// every other byte written `_` and two hex digits, so two servers never share a name,
/// even on a filesystem that ignores case. A name
/// longer than 100 bytes keeps its first 80 and ends with `~` and the first 16 hex
/// digits of the whole name's SHA-256.
fn server_dir(server: &Server) -> String {
    let name: String = server
        .as_str()
        .bytes()
        .map(|b| {
            if b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-') {
                char::from(b).to_string()
            } else {
                format!("_{b:02x}")
            }
        })
        .collect();
    if name.len() <= MAX_SERVER_DIR {
        name
    } else {
        format!("{}~{}", &name[..80], sha256_prefix(&name))
    }
}

/// The directory of every server's state.
fn state_root(env: &Env) -> Result<PathBuf, String> {
    env.cache_dir().map(|d| d.join("state")).ok_or_else(|| {
        if cfg!(windows) {
            "no place for the CLI's state: set LOCALAPPDATA or XDG_CACHE_HOME to an absolute path"
        } else {
            "no place for the CLI's state: set HOME or XDG_CACHE_HOME to an absolute path"
        }
        .to_owned()
    })
}

/// The state of one server and token, for one session.
#[derive(Clone, Debug)]
pub struct Local {
    root: PathBuf,
    session: String,
}

impl Local {
    /// The state kept for `server` and `token`, in this session.
    pub fn new(env: &Env, server: &Server, token: &str) -> Result<Local, String> {
        Ok(Local {
            root: state_root(env)?
                .join(server_dir(server))
                .join(fingerprint(token)),
            session: session(env)?,
        })
    }

    /// The state file of `card`.
    pub fn card(&self, card: &CardRef) -> CardFile {
        let dir = self
            .root
            .join(dir_name(&card.project))
            .join(dir_name(&card.code));
        CardFile {
            json: dir.join(format!("{}.json", self.session)),
            lock: dir.join(format!("{}.lock", self.session)),
            dir,
        }
    }
}

/// One card's state file and its lock.
#[derive(Clone, Debug)]
pub struct CardFile {
    dir: PathBuf,
    json: PathBuf,
    lock: PathBuf,
}

impl CardFile {
    /// Runs `change` on the card's state inside its lock, and writes the state back
    /// when it changed.
    pub fn update<R>(&self, change: impl FnOnce(&mut CardState) -> R) -> Result<R, String> {
        crate::write::private_dir(&self.dir)?;
        let _lock = lock(&self.lock)?;
        let before = read(&self.json)?;
        let mut state = before.clone();
        let out = change(&mut state);
        if state != before {
            write(&self.json, &state)?;
        }
        Ok(out)
    }

    /// The card's state, read inside its lock. A card with no state yet reads empty,
    /// and reading it creates nothing; a card directory others can open is refused.
    pub fn read(&self) -> Result<CardState, String> {
        if !self.dir.is_dir() {
            return Ok(CardState::default());
        }
        crate::write::private_dir(&self.dir)?;
        let _lock = lock(&self.lock)?;
        read(&self.json)
    }
}

/// Holds an exclusive lock on `path` until dropped.
fn lock(path: &Path) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    file.lock()
        .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    Ok(file)
}

fn read(path: &Path) -> Result<CardState, String> {
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CardState::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&text)
        .map_err(|e| e.to_string())
        .and_then(|v| CardState::from_json(&v))
        .map_err(|e| {
            format!(
                "{} is not a state file ({e}); run `cardplan cache clear` once you have checked it",
                path.display()
            )
        })
}

/// Writes `state` to `path` whole: a temporary file, then a rename.
fn write(path: &Path, state: &CardState) -> Result<(), String> {
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::now_v7()));
    let mut text = serde_json::to_vec_pretty(&state.to_json()).expect("a JSON value serializes");
    text.push(b'\n');
    let written = private_file(&tmp)
        .and_then(|mut file| file.write_all(&text).and_then(|()| file.sync_all()))
        .and_then(|()| fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })?;
    // The new state is in place; a filesystem that cannot flush a directory keeps it.
    let _ = sync_dir(path);
    Ok(())
}

/// Flushes the directory holding `path`, so a rename survives a crash. Only Unix can
/// open a directory for this; elsewhere the rename is left to the filesystem.
fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Deletes the state files kept for `server`, every token and session, of one card,
/// of `project` or of every project, each inside its card's lock, with any temporary file a crashed
/// write left; the lock files stay. A run whose request was out meanwhile finds no
/// pending write to settle, though a prime keeps the versions it was answered.
/// Answers how many files went.
pub fn clear(env: &Env, server: &Server, only: Only<'_>) -> Result<usize, String> {
    let (project, code) = match only {
        Only::All => (None, None),
        Only::Project(p) => (Some(p), None),
        Only::Card(c) => (Some(c.project.as_str()), Some(c.code.as_str())),
    };
    let state = state_root(env)?;
    let root = state.join(server_dir(server));
    // Clearing never leaves the cache, so a linked state or server directory is refused.
    for dir in [&state, &root] {
        if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "{} is a link; cache clear does not follow links",
                dir.display()
            ));
        }
    }
    let mut removed = 0;
    for token in dirs(&root)? {
        for project_dir in dirs(&token)? {
            if project.is_some_and(|p| project_dir.file_name() != Some(dir_name(p).as_ref())) {
                continue;
            }
            for card in dirs(&project_dir)? {
                if code.is_some_and(|c| card.file_name() != Some(dir_name(c).as_ref())) {
                    continue;
                }
                for entry in entries(&card)? {
                    let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    // A state file, or a temporary file a crashed write left.
                    let (session, counted) = match name.strip_suffix(".json") {
                        Some(session) => (session, true),
                        // `<session>.json.<uuid>.tmp`: the uuid holds no `.`, and the
                        // session may hold `.json.`, so split at the last one.
                        None => match name
                            .strip_suffix(".tmp")
                            .and_then(|n| n.rsplit_once(".json."))
                        {
                            Some((session, _)) => (session, false),
                            None => continue,
                        },
                    };
                    let _lock = lock(&card.join(format!("{session}.lock")))?;
                    match fs::remove_file(&entry) {
                        Ok(()) => removed += usize::from(counted),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(format!("cannot remove {}: {e}", entry.display())),
                    }
                }
            }
        }
    }
    Ok(removed)
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    match fs::read_dir(dir) {
        Ok(list) => list
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()
            .map_err(|e| format!("cannot read {}: {e}", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", dir.display())),
    }
}

/// What `clear` deletes.
#[derive(Clone, Copy, Debug)]
pub enum Only<'a> {
    All,
    Project(&'a str),
    Card(&'a CardRef),
}

/// The directories in `dir`, not following links, so clearing never leaves the cache.
fn dirs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(entries(dir)?
        .into_iter()
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An environment whose cache is a fresh directory, removed when dropped.
    struct Scratch(PathBuf, Env);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(session: Option<&str>) -> Scratch {
        let root = std::env::temp_dir().join(format!("cardplan-state-{}", uuid::Uuid::now_v7()));
        let mut vars = BTreeMap::from([(
            "XDG_CACHE_HOME".to_owned(),
            root.to_str().unwrap().to_owned(),
        )]);
        if let Some(s) = session {
            vars.insert("CARDPLAN_SESSION".into(), s.into());
        }
        Scratch(root, Env::from_vars(vars))
    }

    fn server() -> Server {
        Server::parse("https://plan.example").unwrap()
    }

    fn card(code: &str) -> CardRef {
        CardRef {
            project: "demo".into(),
            code: code.into(),
        }
    }

    #[test]
    fn a_fingerprint_is_the_start_of_the_tokens_sha256() {
        // SHA-256("abc") starts ba7816bf8f01cfea.
        assert_eq!(fingerprint("abc"), "ba7816bf8f01cfea");
    }

    #[test]
    fn session_names_name_files() {
        let env = |v: &str| Env::from_vars(BTreeMap::from([("CARDPLAN_SESSION".into(), v.into())]));
        assert_eq!(session(&Env::default()).unwrap(), "default");
        assert_eq!(session(&env("agent-2.a_b")).unwrap(), "agent-2.a_b");
        assert_eq!(session(&env("")).unwrap(), "default");
        assert_eq!(session(&env("console")).unwrap(), "console");
        assert_eq!(session(&env("com10")).unwrap(), "com10");
        let long = "a".repeat(65);
        for bad in [
            "../x", ".hidden", "a b", "a/b", &long, "Agent", "con", "nul.x", "com1", "lpt9.log",
        ] {
            assert!(session(&env(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn servers_get_distinct_directory_names() {
        let a = server_dir(&Server::parse("https://plan.example").unwrap());
        let b = server_dir(&Server::parse("https://plan.example:8443").unwrap());
        assert_ne!(a, b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            "{a}"
        );
        // A long address with a path prefix still fits a file name, and stays distinct.
        let long = |end: &str| {
            server_dir(
                &Server::parse(&format!("https://plan.example/{}{end}", "p/".repeat(80))).unwrap(),
            )
        };
        let (x, y) = (long("x"), long("y"));
        assert!(x.len() <= 100, "{x}");
        assert_ne!(x, y);
        // Paths differing only in case differ on a filesystem that ignores case too.
        let path =
            |p: &str| server_dir(&Server::parse(&format!("https://plan.example/{p}")).unwrap());
        assert_ne!(path("Plan").to_lowercase(), path("plan").to_lowercase());
    }

    #[test]
    fn a_card_or_project_named_like_a_windows_device_gets_a_safe_directory() {
        let s = scratch(None);
        let local = Local::new(&s.1, &server(), "t").unwrap();
        let con = CardRef {
            project: "nul".into(),
            code: "CON".into(),
        };
        let file = local.card(&con);
        assert!(
            file.json.ends_with("nul_/CON_/default.json"),
            "{}",
            file.json.display()
        );
        assert!(
            local
                .card(&card("COM10"))
                .json
                .ends_with("demo/COM10/default.json")
        );
        file.update(|st| st.claim_id = Some("c".into())).unwrap();
        assert_eq!(clear(&s.1, &server(), Only::Project("nul")).unwrap(), 1);
    }

    #[test]
    fn reading_a_card_with_no_state_creates_nothing() {
        let s = scratch(None);
        let file = Local::new(&s.1, &server(), "t").unwrap().card(&card("C9"));
        assert_eq!(file.read().unwrap(), CardState::default());
        assert!(!file.dir.exists(), "{}", file.dir.display());
        // A card directory others can open is not read.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.update(|st| st.claim_id = Some("c".into())).unwrap();
            fs::set_permissions(&file.dir, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(file.read().unwrap_err().contains("only you can open"));
        }
    }

    #[test]
    fn each_card_token_and_session_keeps_its_own_file() {
        let s = scratch(None);
        let local = Local::new(&s.1, &server(), "token-a").unwrap();
        local
            .card(&card("C1"))
            .update(|st| st.claim_id = Some("c1".into()))
            .unwrap();
        assert_eq!(
            local.card(&card("C1")).read().unwrap().claim_id.as_deref(),
            Some("c1")
        );
        assert_eq!(
            local.card(&card("C2")).read().unwrap(),
            CardState::default()
        );
        let other_token = Local::new(&s.1, &server(), "token-b").unwrap();
        assert_eq!(
            other_token.card(&card("C1")).read().unwrap(),
            CardState::default()
        );
        let mut vars = s.1.vars.clone();
        vars.insert("CARDPLAN_SESSION".into(), "two".into());
        let other_session = Local::new(&Env::from_vars(vars), &server(), "token-a").unwrap();
        assert_eq!(
            other_session.card(&card("C1")).read().unwrap(),
            CardState::default()
        );
        let file = local.card(&card("C1")).json;
        assert!(file.ends_with("demo/C1/default.json"), "{}", file.display());
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.contains("token-a"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&local.card(&card("C1")).lock), 0o600);
        }
    }

    #[test]
    fn versions_only_move_forward_and_missing_keys_keep_their_value() {
        let mut st = CardState::default();
        let none = st.merge_versions(json!({"workflow": 3, "title": 1}).as_object().unwrap());
        assert!(none.is_empty());
        let behind = st.merge_versions(json!({"workflow": 2, "links": 4}).as_object().unwrap());
        assert_eq!(
            behind,
            [Behind {
                key: "workflow".into(),
                kept: 3,
                answered: 2
            }]
        );
        assert_eq!(
            st.versions,
            BTreeMap::from([
                ("links".into(), 4),
                ("title".into(), 1),
                ("workflow".into(), 3)
            ])
        );
    }

    #[test]
    fn a_state_reads_back_whole() {
        let s = scratch(Some("agent"));
        let file = Local::new(&s.1, &server(), "t").unwrap().card(&card("C1"));
        let pending = Pending {
            write_id: "w".into(),
            method: "POST".into(),
            path: "/api/v1/cards/demo/C1/status".into(),
            body: r#"{"to":"review"}"#.into(),
            summary: json!({"op": "status", "to": "review"}),
        };
        let state = CardState {
            claim_id: Some("c".into()),
            versions: BTreeMap::from([("workflow".into(), 2)]),
            workflow: Some("merge".into()),
            pending: Some(pending),
        };
        file.update(|st| *st = state.clone()).unwrap();
        assert_eq!(file.read().unwrap(), state);
        fs::write(&file.json, "[]").unwrap();
        assert!(file.read().unwrap_err().contains("not a state file"));
    }

    #[test]
    fn concurrent_updates_never_lose_one() {
        let s = scratch(None);
        let file = Local::new(&s.1, &server(), "t").unwrap().card(&card("C1"));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let file = file.clone();
                std::thread::spawn(move || {
                    file.update(|st| {
                        let n = st.versions.get("n").copied().unwrap_or(0);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        st.versions.insert("n".into(), n + 1);
                        st.versions.insert(format!("t{i}"), 1);
                    })
                    .unwrap();
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(file.read().unwrap().versions["n"], 8);
    }

    #[test]
    fn clearing_removes_state_files_and_keeps_the_locks() {
        let s = scratch(None);
        let local = Local::new(&s.1, &server(), "t").unwrap();
        for code in ["C1", "C2"] {
            local
                .card(&card(code))
                .update(|st| st.claim_id = Some("c".into()))
                .unwrap();
        }
        let other = CardRef {
            project: "else".into(),
            code: "C1".into(),
        };
        local
            .card(&other)
            .update(|st| st.claim_id = Some("c".into()))
            .unwrap();
        // One card's state goes alone.
        assert_eq!(clear(&s.1, &server(), Only::Card(&card("C2"))).unwrap(), 1);
        assert_eq!(
            local.card(&card("C2")).read().unwrap(),
            CardState::default()
        );
        assert!(local.card(&card("C1")).read().unwrap().claim_id.is_some());
        local
            .card(&card("C2"))
            .update(|st| st.claim_id = Some("c".into()))
            .unwrap();
        // A crashed write's temporary file goes too, without counting as a state file.
        let c1 = local.card(&card("C1"));
        let tmp = c1.dir.join("default.json.0192.tmp");
        fs::write(&tmp, "{}").unwrap();
        // A session named `a.json.x` locks its own lock file, not `a.lock`.
        let odd = c1.dir.join("a.json.x.json.0193.tmp");
        fs::write(&odd, "{}").unwrap();
        assert_eq!(clear(&s.1, &server(), Only::Project("demo")).unwrap(), 2);
        assert!(!tmp.exists());
        assert!(!odd.exists());
        assert!(c1.dir.join("a.json.x.lock").exists());
        assert!(!c1.dir.join("a.lock").exists());
        // A linked directory is not followed.
        #[cfg(unix)]
        let outside = {
            let outside = s.0.join("outside");
            fs::create_dir_all(outside.join("C1")).unwrap();
            fs::write(outside.join("C1/default.json"), "{}").unwrap();
            let token_dir = c1.dir.parent().unwrap().parent().unwrap();
            std::os::unix::fs::symlink(&outside, token_dir.join("linked")).unwrap();
            outside
        };
        assert_eq!(
            local.card(&card("C1")).read().unwrap(),
            CardState::default()
        );
        assert!(local.card(&card("C1")).lock.exists());
        assert!(local.card(&other).read().unwrap().claim_id.is_some());
        assert_eq!(clear(&s.1, &server(), Only::All).unwrap(), 1);
        assert_eq!(clear(&s.1, &server(), Only::All).unwrap(), 0);
        #[cfg(unix)]
        {
            assert!(outside.join("C1/default.json").exists());
            // A linked server directory is refused whole.
            let server_root = s.0.join("cardplan/state").join(server_dir(&server()));
            fs::remove_dir_all(&server_root).unwrap();
            std::os::unix::fs::symlink(&outside, &server_root).unwrap();
            assert!(
                clear(&s.1, &server(), Only::All)
                    .unwrap_err()
                    .contains("is a link")
            );
            assert!(outside.join("C1/default.json").exists());
        }
    }
}
