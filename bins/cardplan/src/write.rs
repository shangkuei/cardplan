//! Writes: each command first resolves its write into one fixed request (method, path
//! and body bytes) together with the command line that reproduces it. The request sent,
//! the body file and the rerun line all come from that one value, so a rerun sends the
//! same bytes and the server answers from its receipt instead of writing twice.

use crate::client::{Answer, Api, Failure, Method, parse};
use crate::settings::private_file;
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Exit code when a write's outcome is unknown and the rerun line was printed.
pub const EXIT_UNKNOWN: u8 = 4;

/// The exit code when a write still to be sent went instead of the command given.
pub const EXIT_REPLAYED: u8 = 3;

/// The most characters a write id may hold, as the server accepts.
const MAX_WRITE_ID_CHARS: usize = 128;

/// One write, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub method: Method,
    /// The API path, query included.
    pub path: String,
    /// The body bytes, sent as they are.
    pub body: Vec<u8>,
    /// The arguments after `cardplan` that resolve to this same write, without
    /// `--server`, `--write-id` and `--from-file`. Built from the resolved target, so it
    /// never depends on the default project.
    pub rerun: Vec<String>,
    /// A content write: its body is saved to a private file and the rerun line names
    /// that file (`--from-file`) instead of repeating the content.
    pub content: bool,
    /// What the body is: its `Content-Type`, and the name of its saved file.
    pub media: Media,
}

/// What a write's body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Json,
    /// A plan file, sent as the user wrote it.
    Yaml,
}

impl Media {
    /// The `Content-Type` the body goes with.
    pub fn content_type(self) -> &'static str {
        match self {
            Media::Json => "application/json",
            Media::Yaml => "application/yaml",
        }
    }

    /// The extension of the body's saved file.
    fn extension(self) -> &'static str {
        match self {
            Media::Json => "json",
            Media::Yaml => "yaml",
        }
    }
}

/// What a write's answer holds when cardplan gave it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Expect {
    /// A JSON object.
    #[default]
    Object,
    /// An object listing the apply's `changes`.
    Changes,
}

impl Expect {
    fn holds(self, answer: &Value) -> bool {
        match self {
            Expect::Object => answer.is_object(),
            Expect::Changes => answer["changes"].is_object(),
        }
    }

    /// What an answer that does not hold it lacks.
    fn lacking(self) -> &'static str {
        match self {
            Expect::Object => "cardplan's JSON",
            Expect::Changes => "the changes an apply lists",
        }
    }
}

impl Write {
    /// The command this write comes from, such as `card edit`: the first two words of
    /// its rerun arguments that are not flags.
    pub fn command(&self) -> String {
        self.rerun
            .iter()
            .filter(|w| !w.starts_with('-'))
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Where a content write's body comes from or goes.
#[derive(Clone, Debug, Default)]
pub struct BodyFiles {
    /// The private directory new body files go in; `None` when no home is known.
    pub dir: Option<PathBuf>,
    /// The file a rerun sends (`--from-file`).
    pub from_file: Option<PathBuf>,
}

/// 1 to 128 ASCII letters, digits, `-`, `_`, `.` or `:`.
pub fn valid_write_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_WRITE_ID_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// The write id given, or a new UUIDv7.
pub fn write_id(given: Option<&str>) -> Result<String, String> {
    match given {
        Some(id) if valid_write_id(id) => Ok(id.to_owned()),
        Some(id) => Err(format!(
            "`{id}` is not a write id (1 to 128 ASCII letters, digits, - _ . :)"
        )),
        None => Ok(uuid::Uuid::now_v7().to_string()),
    }
}

/// Sends `write` once with `write_id`. A content write's body is first saved to its body
/// file (or, on a rerun, is already in `files.from_file`). On an unknown outcome the
/// rerun line goes to stderr and the failure is [`Failure::Unknown`]. A 2xx answer is
/// cardplan's only when it holds what `expects` names.
///
/// The CLI's own body file goes once nothing can be waiting on it: after the server's
/// own answer, or, when this run wrote the file, after any answer that shows the request
/// was not applied. A rerun keeps it until the server itself answers, since an earlier
/// attempt may have been applied.
pub fn send(
    api: &dyn Api,
    write: &Write,
    write_id: &str,
    files: &BodyFiles,
    expects: Expect,
) -> Result<Value, Failure> {
    let (file, fresh) = match (write.content, &files.from_file) {
        (false, _) => (None, false),
        (true, Some(path)) => (Some(path.clone()), false),
        (true, None) => {
            let dir = files.dir.as_deref().ok_or_else(|| {
                if cfg!(windows) {
                    "no place for the request body: set LOCALAPPDATA or XDG_CACHE_HOME to an absolute path"
                } else {
                    "no place for the request body: set HOME or XDG_CACHE_HOME to an absolute path"
                }
                .to_owned()
            })?;
            private_dir(dir)?;
            let path = body_file(dir, api.server().as_str(), write, write_id);
            let fresh = save(&path, &write.body)?;
            (Some(path), fresh)
        }
    };
    // Only the CLI's own file, never one the user wrote: the file this request gets
    // in a `cardplan/writes` directory, whichever cache directory saved it.
    let name = body_file(Path::new(""), api.server().as_str(), write, write_id);
    let own = file.as_deref().filter(|path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        path.file_name() == name.file_name()
            && path
                .parent()
                .is_some_and(|d| d.ends_with(Path::new("cardplan").join("writes")))
    });
    let settle = |settled: bool| {
        if let Some(path) = own {
            if settled {
                let _ = std::fs::remove_file(path);
            } else {
                eprintln!(
                    "The write may have been applied by an earlier attempt, so the request body stays in {}. To send it again:\n  {}",
                    path.display(),
                    rerun_line(api.server().as_str(), write, write_id, Some(path))
                );
            }
        }
    };
    match api.send_as(
        write.method,
        &write.path,
        Some(&write.body),
        Some(write_id),
        write.media.content_type(),
    ) {
        Answer::Unknown { reason } => {
            eprintln!(
                "The write's outcome is unknown ({reason}). Run this exact line again with the same token; if the server already applied it, it answers with the original result and writes nothing more:\n  {}",
                rerun_line(api.server().as_str(), write, write_id, file.as_deref())
            );
            Err(Failure::Unknown)
        }
        Answer::NotSent { reason } => {
            settle(fresh);
            Err(Failure::Local(reason))
        }
        Answer::Definite { status, body } => {
            let answer = parse(status, &body);
            let (from_cardplan, code) = match &answer {
                Ok(value) => (expects.holds(value), None),
                Err(Failure::Api { body, .. }) => (body["code"].is_string(), body["code"].as_str()),
                Err(_) => (false, None),
            };
            // A fresh request that got any definite answer was either applied and
            // answered, or never reached a write. A rerun's earlier attempt may have been
            // applied, so its body goes only once an answer settles that: a success or
            // replay, a conflict or validation error from the write itself, or a 400,
            // which the same bytes got the first time too. Sign-in, scope, a gateway's
            // page, or the id answering another token (`write_id_reused`) keep it.
            // A `body_invalid` 400 may come from a body cut off on the way, not from
            // the bytes themselves, so it settles nothing either.
            let settles = matches!(status, 200..=299 | 400 | 409 | 422)
                && !matches!(code, Some("write_id_reused" | "body_invalid"));
            settle(fresh || (from_cardplan && settles));
            match answer {
                Ok(_) if !from_cardplan => Err(Failure::Local(format!(
                    "{} answered {status} without {}, so this is not cardplan's answer: check the server address",
                    api.server().as_str(),
                    expects.lacking()
                ))),
                other => other,
            }
        }
    }
}

/// Where the body of the content write `write_id` is kept until the server answers.
/// The name is a hash of the server, method, path and write id, so the same write id
/// used for another request or server never shares (or removes) this file, and ids
/// that differ only in case stay apart on case-insensitive filesystems.
pub fn body_file(dir: &Path, server: &str, write: &Write, write_id: &str) -> PathBuf {
    // FNV-1a: stable across runs and builds, which a file name needs.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [server, write.method.as_str(), write.path.as_str(), write_id] {
        for byte in part.bytes().chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    dir.join(format!("{hash:016x}.{}", write.media.extension()))
}

/// Creates `dir` readable by the user only, and refuses one that others can reach.
pub(crate) fn private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        builder.mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "{} must be a directory only you can open (mode 0700)",
                dir.display()
            ));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    builder
        .create(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))
}

/// Saves `body` to `path`; whether this call wrote it.
fn save(path: &Path, body: &[u8]) -> Result<bool, String> {
    // A body file left by an earlier run with the same write id belongs to that run's
    // rerun line: keep it when it holds this same request, refuse otherwise.
    let existing = |found: Vec<u8>| {
        if found == body {
            Ok(false)
        } else {
            Err(format!(
                "{} holds another request with this write id; rerun that one or use a new id",
                path.display()
            ))
        }
    };
    match std::fs::read(path) {
        Ok(found) => return existing(found),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    }
    // Written whole to a temporary file, then linked into place, so no run ever reads
    // a part-written body file and a crash leaves none behind under its name.
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
    let written =
        private_file(&tmp).and_then(|mut file| file.write_all(body).and_then(|()| file.sync_all()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    let linked = std::fs::hard_link(&tmp, path);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        // Another run with this write id saved it first: the same request or not.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::read(path) {
            Ok(found) => existing(found),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        },
        Err(e) => Err(format!("cannot create {}: {e}", path.display())),
    }
}

/// The full command that sends `write` again: the original server, the resolved target,
/// the write id, and the body file for content writes. It never carries the token.
pub fn rerun_line(server: &str, write: &Write, write_id: &str, file: Option<&Path>) -> String {
    let mut args: Vec<String> = vec!["cardplan".into()];
    // Arguments after a `--` stay last, after the flags added here (only status, note
    // and reserve reruns have one; other values go as `--key=value`).
    let split = write
        .rerun
        .iter()
        .position(|a| a == "--")
        .unwrap_or(write.rerun.len());
    args.extend(write.rerun[..split].iter().cloned());
    // `--key=value`, so a value starting with `-` reads back as a value.
    args.extend([
        format!("--server={server}"),
        format!("--write-id={write_id}"),
    ]);
    if let Some(path) = file {
        // Absolute, so the line works from any directory.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        args.push(format!("--from-file={}", path.display()));
    }
    args.extend(write.rerun[split..].iter().cloned());
    args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

/// `arg` as a POSIX shell word.
pub fn quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./:=@%+,".contains(&b));
    if plain {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Server;
    use std::cell::RefCell;

    #[test]
    fn a_write_names_its_command() {
        let w = Write {
            method: Method::Patch,
            path: "/x".into(),
            body: Vec::new(),
            rerun: ["--json", "plan", "edit", "demo/r"]
                .map(String::from)
                .to_vec(),
            content: true,
            media: Media::Json,
        };
        assert_eq!(w.command(), "plan edit");
    }

    /// A request as sent: method, path, body, write id and content type.
    type Sent = (Method, String, Option<Vec<u8>>, Option<String>, String);

    struct Fake {
        server: Server,
        answer: Answer,
        sent: RefCell<Vec<Sent>>,
    }

    impl Api for Fake {
        fn send_as(
            &self,
            method: Method,
            path: &str,
            body: Option<&[u8]>,
            write_id: Option<&str>,
            content_type: &str,
        ) -> Answer {
            self.sent.borrow_mut().push((
                method,
                path.to_owned(),
                body.map(<[u8]>::to_vec),
                write_id.map(str::to_owned),
                content_type.to_owned(),
            ));
            self.answer.clone()
        }

        fn server(&self) -> &Server {
            &self.server
        }
    }

    fn fake(answer: Answer) -> Fake {
        Fake {
            server: Server::parse("https://plan.example").unwrap(),
            answer,
            sent: RefCell::new(Vec::new()),
        }
    }

    fn project_write() -> Write {
        Write {
            method: Method::Post,
            path: "/api/v1/projects".into(),
            body: r#"{"name":"示範 計畫","slug":"demo"}"#.as_bytes().to_vec(),
            rerun: vec![
                "project".into(),
                "add".into(),
                "demo".into(),
                "--name=示範 計畫".into(),
            ],
            content: false,
            media: Media::Json,
        }
    }

    fn content_write() -> Write {
        Write {
            method: Method::Put,
            path: "/api/v1/schemas/demo/risk".into(),
            body: br#"{"definition":{},"ifVersion":1}"#.to_vec(),
            rerun: vec![
                "schema".into(),
                "put".into(),
                "risk".into(),
                "--project=demo".into(),
            ],
            content: true,
            media: Media::Json,
        }
    }

    /// The body file of `content_write()` sent to the fake server as `id`.
    fn saved(dir: &Path, id: &str) -> PathBuf {
        let server = Server::parse("https://plan.example").unwrap();
        body_file(dir, server.as_str(), &content_write(), id)
    }

    /// A fresh private body directory, removed when the test ends.
    struct Scratch {
        root: PathBuf,
        files: BodyFiles,
    }

    impl std::ops::Deref for Scratch {
        type Target = BodyFiles;

        fn deref(&self) -> &BodyFiles {
            &self.files
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn files() -> Scratch {
        let root = std::env::temp_dir().join(format!("cardplan-test-{}", uuid::Uuid::now_v7()));
        let dir = root.join("cardplan").join("writes");
        Scratch {
            root,
            files: BodyFiles {
                dir: Some(dir),
                from_file: None,
            },
        }
    }

    #[test]
    fn write_ids_are_short_ascii_tokens() {
        assert!(write_id(None).unwrap().len() == 36);
        assert_eq!(write_id(Some("a:b.c_d-1")).unwrap(), "a:b.c_d-1");
        for bad in ["", "a b", "é", "a/b"] {
            assert!(write_id(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(write_id(Some(&"a".repeat(129))).is_err());
    }

    #[test]
    fn shell_words_are_quoted_only_when_needed() {
        assert_eq!(quote("demo/round-4"), "demo/round-4");
        assert_eq!(quote("Opus 5.5"), "'Opus 5.5'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("$HOME"), "'$HOME'");
    }

    #[test]
    fn a_rerun_line_pins_the_server_and_the_write_id() {
        assert_eq!(
            rerun_line("https://plan.example", &project_write(), "id-1", None),
            "cardplan project add demo '--name=示範 計畫' --server=https://plan.example --write-id=id-1"
        );
        assert_eq!(
            rerun_line(
                "https://plan.example",
                &content_write(),
                "id-2",
                Some(Path::new("/tmp/my body.json"))
            ),
            "cardplan schema put risk --project=demo --server=https://plan.example --write-id=id-2 '--from-file=/tmp/my body.json'"
        );
    }

    #[test]
    fn an_unknown_outcome_is_its_own_failure_and_a_definite_one_is_parsed() {
        let api = fake(Answer::Unknown {
            reason: "the server answered 503".into(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-5", &files(), Expect::Object),
            Err(Failure::Unknown)
        ));
        let sent = api.sent.borrow();
        assert_eq!(sent[0].2.as_deref(), Some(project_write().body.as_slice()));
        assert_eq!(sent[0].3.as_deref(), Some("id-5"));
        let api = fake(Answer::Definite {
            status: 201,
            body: br#"{"slug":"demo"}"#.to_vec(),
        });
        assert_eq!(
            send(&api, &project_write(), "id-6", &files(), Expect::Object).unwrap()["slug"],
            "demo"
        );
        let api = fake(Answer::Definite {
            status: 200,
            body: b"<html>portal</html>".to_vec(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-8", &files(), Expect::Object),
            Err(Failure::Local(m)) if m.contains("without cardplan's JSON")
        ));
        let api = fake(Answer::NotSent {
            reason: "bad header".into(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-7", &files(), Expect::Object),
            Err(Failure::Local(_))
        ));
    }

    #[test]
    fn an_unknown_outcome_keeps_the_body_file_and_the_rerun_removes_it() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        let write = content_write();
        let api = fake(Answer::Unknown {
            reason: "timeout".into(),
        });
        assert!(matches!(
            send(&api, &write, "id-1", &files, Expect::Object),
            Err(Failure::Unknown)
        ));
        let file = saved(&dir, "id-1");
        assert_eq!(std::fs::read(&file).unwrap(), write.body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }
        // The rerun names the file and sends its bytes with the same id.
        let api = fake(Answer::Definite {
            status: 200,
            body: br#"{"version":2}"#.to_vec(),
        });
        let rerun = BodyFiles {
            from_file: Some(file.clone()),
            ..BodyFiles::clone(&files)
        };
        send(&api, &write, "id-1", &rerun, Expect::Object).unwrap();
        assert_eq!(api.sent.borrow()[0].3.as_deref(), Some("id-1"));
        assert!(!file.exists(), "the CLI's own body file is removed");
    }

    #[test]
    fn a_users_own_file_is_never_removed() {
        let files = files();
        let own = std::env::temp_dir().join(format!("cardplan-own-{}.json", uuid::Uuid::now_v7()));
        std::fs::write(&own, b"{}").unwrap();
        let api = fake(Answer::Definite {
            status: 422,
            body: br#"{"code":"field_invalid"}"#.to_vec(),
        });
        let rerun = BodyFiles {
            from_file: Some(own.clone()),
            ..BodyFiles::clone(&files)
        };
        assert!(matches!(
            send(&api, &content_write(), "own-1", &rerun, Expect::Object),
            Err(Failure::Api { status: 422, .. })
        ));
        assert!(own.exists());
        std::fs::remove_file(own).unwrap();
    }

    #[test]
    fn a_rerun_from_another_cache_directory_still_settles_its_body_file() {
        // Saved under one cache directory, rerun with another one set.
        let first = files();
        let saved_at = saved(first.dir.as_deref().unwrap(), "moved");
        std::fs::create_dir_all(saved_at.parent().unwrap()).unwrap();
        std::fs::write(&saved_at, content_write().body).unwrap();
        // A file with the same name outside a `cardplan/writes` directory is the user's.
        let users = first.root.join("mine").join(saved_at.file_name().unwrap());
        std::fs::create_dir_all(users.parent().unwrap()).unwrap();
        std::fs::write(&users, content_write().body).unwrap();
        let other = files();
        let ok = || {
            fake(Answer::Definite {
                status: 200,
                body: br#"{"version":2}"#.to_vec(),
            })
        };
        for (path, kept) in [(&users, true), (&saved_at, false)] {
            let rerun = BodyFiles {
                from_file: Some(path.clone()),
                ..BodyFiles::clone(&other)
            };
            send(&ok(), &content_write(), "moved", &rerun, Expect::Object).unwrap();
            assert_eq!(path.exists(), kept, "{}", path.display());
        }
    }

    #[test]
    fn a_write_id_whose_body_file_holds_another_request_is_refused() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        private_dir(&dir).unwrap();
        std::fs::write(saved(&dir, "clash"), b"other").unwrap();
        let api = fake(Answer::Definite {
            status: 200,
            body: b"{}".to_vec(),
        });
        let err = send(&api, &content_write(), "clash", &files, Expect::Object).unwrap_err();
        assert!(matches!(err, Failure::Local(m) if m.contains("another request")));
        assert!(api.sent.borrow().is_empty(), "nothing was sent");
    }

    #[test]
    fn save_links_a_whole_file_into_place_and_leaves_no_temporary_file() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        private_dir(&dir).unwrap();
        let path = dir.join("a.json");
        assert!(save(&path, b"{}").unwrap(), "this call wrote it");
        assert!(!save(&path, b"{}").unwrap(), "the same request is shared");
        assert!(save(&path, b"[]").is_err());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a.json"]);
        // A dangling link in its place is an error, not a loop.
        #[cfg(unix)]
        {
            let link = dir.join("b.json");
            std::os::unix::fs::symlink(dir.join("gone"), &link).unwrap();
            assert!(save(&link, b"{}").is_err());
        }
    }

    #[test]
    fn a_fresh_request_that_was_not_applied_removes_its_body_file() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        for (id, answer) in [
            (
                "gate",
                Answer::Definite {
                    status: 403,
                    body: b"<html>Access denied</html>".to_vec(),
                },
            ),
            (
                "unsent",
                Answer::NotSent {
                    reason: "cannot reach the server".into(),
                },
            ),
        ] {
            assert!(send(&fake(answer), &content_write(), id, &files, Expect::Object).is_err());
            assert!(!saved(&dir, id).exists(), "{id}");
        }
    }

    #[test]
    fn a_rerun_keeps_its_body_file_until_cardplan_itself_answers() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        let write = content_write();
        let unknown = fake(Answer::Unknown {
            reason: "timeout".into(),
        });
        assert!(send(&unknown, &write, "r", &files, Expect::Object).is_err());
        let file = saved(&dir, "r");
        let rerun = BodyFiles {
            from_file: Some(file.clone()),
            ..files.clone()
        };
        for answer in [
            Answer::NotSent {
                reason: "cannot reach the server".into(),
            },
            Answer::Definite {
                status: 404,
                body: br#"{"code":"not_found"}"#.to_vec(),
            },
            Answer::Definite {
                status: 403,
                body: b"<html>Access denied</html>".to_vec(),
            },
            // A body cut off on the way to the server.
            Answer::Definite {
                status: 400,
                body: br#"{"code":"body_invalid"}"#.to_vec(),
            },
        ] {
            assert!(send(&fake(answer), &write, "r", &rerun, Expect::Object).is_err());
            assert!(file.exists(), "the first attempt may have been applied");
        }
        // The original command again, with the same id, finds the same body saved.
        let again = fake(Answer::NotSent {
            reason: "cannot reach the server".into(),
        });
        assert!(send(&again, &write, "r", &files, Expect::Object).is_err());
        assert!(file.exists());
        let conflict = fake(Answer::Definite {
            status: 409,
            body: br#"{"code":"version_conflict"}"#.to_vec(),
        });
        assert!(send(&conflict, &write, "r", &rerun, Expect::Object).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn a_write_id_names_a_body_file_per_server_and_request() {
        let dir = Path::new("/d");
        let write = content_write();
        let other_path = Write {
            path: "/api/v1/schemas/demo/cost".into(),
            ..content_write()
        };
        let a = body_file(dir, "https://a.example/", &write, "id");
        assert_eq!(a, body_file(dir, "https://a.example/", &write, "id"));
        assert_ne!(a, body_file(dir, "https://b.example/", &write, "id"));
        assert_ne!(a, body_file(dir, "https://a.example/", &other_path, "id"));
        assert_ne!(a, body_file(dir, "https://a.example/", &write, "ID"));
    }

    #[test]
    fn a_content_write_without_a_body_directory_is_refused_before_sending() {
        let api = fake(Answer::Definite {
            status: 200,
            body: b"{}".to_vec(),
        });
        let err = send(
            &api,
            &content_write(),
            "x",
            &BodyFiles::default(),
            Expect::Object,
        )
        .unwrap_err();
        assert!(matches!(err, Failure::Local(m) if m.contains("HOME")));
        assert!(api.sent.borrow().is_empty());
    }

    #[test]
    fn a_rerun_refused_before_the_write_id_is_looked_up_keeps_its_body_file() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        let write = content_write();
        let unknown = fake(Answer::Unknown {
            reason: "timeout".into(),
        });
        assert!(send(&unknown, &write, "k", &files, Expect::Object).is_err());
        let file = saved(&dir, "k");
        let rerun = BodyFiles {
            from_file: Some(file.clone()),
            ..BodyFiles::clone(&files)
        };
        for (status, code) in [
            (401, "token_invalid"),
            (403, "out_of_scope"),
            (422, "write_id_reused"),
        ] {
            let api = fake(Answer::Definite {
                status,
                body: format!(r#"{{"code":"{code}"}}"#).into_bytes(),
            });
            assert!(send(&api, &write, "k", &rerun, Expect::Object).is_err());
            assert!(file.exists(), "{code}");
        }
    }

    #[test]
    fn a_fresh_write_that_succeeds_removes_its_body_file() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        let api = fake(Answer::Definite {
            status: 200,
            body: br#"{"version":1}"#.to_vec(),
        });
        send(&api, &content_write(), "ok", &files, Expect::Object).unwrap();
        assert!(!saved(&dir, "ok").exists());
    }

    fn apply_write() -> Write {
        Write {
            method: Method::Post,
            path: "/api/v1/plans/demo/r/apply".into(),
            body: b"cards: []\n".to_vec(),
            rerun: vec!["apply".into(), "--plan=demo/r".into()],
            content: true,
            media: Media::Yaml,
        }
    }

    #[test]
    fn a_write_goes_with_its_media_type() {
        let ok = || {
            fake(Answer::Definite {
                status: 200,
                body: br#"{"changes":{}}"#.to_vec(),
            })
        };
        let api = ok();
        send(&api, &apply_write(), "y", &files(), Expect::Changes).unwrap();
        assert_eq!(api.sent.borrow()[0].4, "application/yaml");
        let api = ok();
        send(&api, &content_write(), "j", &files(), Expect::Object).unwrap();
        assert_eq!(api.sent.borrow()[0].4, "application/json");
    }

    #[test]
    fn a_plain_send_is_json() {
        let api = fake(Answer::Definite {
            status: 200,
            body: b"{}".to_vec(),
        });
        let _ = api.send(Method::Post, "/x", Some(b"{}"), Some("p"));
        assert_eq!(api.sent.borrow()[0].4, "application/json");
    }

    #[test]
    fn a_rerun_keeps_its_body_file_when_the_answer_lacks_what_the_write_expects() {
        let files = files();
        let dir = files.dir.clone().unwrap();
        let write = apply_write();
        let server = Server::parse("https://plan.example").unwrap();
        let file = body_file(&dir, server.as_str(), &write, "a-1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, &write.body).unwrap();
        let rerun = BodyFiles {
            from_file: Some(file.clone()),
            ..BodyFiles::clone(&files)
        };
        // A 200 `{}` is JSON but not an apply's answer: the earlier attempt may stand.
        let api = fake(Answer::Definite {
            status: 200,
            body: b"{}".to_vec(),
        });
        assert!(matches!(
            send(&api, &write, "a-1", &rerun, Expect::Changes),
            Err(Failure::Local(m)) if m.contains("without the changes an apply lists")
        ));
        assert!(file.exists(), "the saved request is kept");
        let api = fake(Answer::Definite {
            status: 200,
            body: br#"{"version":3,"changes":{}}"#.to_vec(),
        });
        send(&api, &write, "a-1", &rerun, Expect::Changes).unwrap();
        assert!(!file.exists(), "cardplan's answer settles it");
    }
}
