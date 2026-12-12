//! Writes: each command first resolves its write into one fixed request (method, path
//! and body bytes) together with the command line that reproduces it. The request sent
//! and the rerun line both come from that one value, so a rerun sends the same bytes and
//! the server answers from its receipt instead of writing twice.

use crate::client::{Answer, Api, Failure, Method, parse};
use serde_json::Value;

/// Exit code when a write's outcome is unknown and the rerun line was printed.
pub const EXIT_UNKNOWN: u8 = 4;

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
    /// `--server` and `--write-id`. Built from the resolved target, so it never depends
    /// on the default project.
    pub rerun: Vec<String>,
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

/// Sends `write` once with `write_id`. On an unknown outcome the rerun line goes to
/// stderr and the failure is [`Failure::Unknown`].
pub fn send(api: &dyn Api, write: &Write, write_id: &str) -> Result<Value, Failure> {
    match api.send(write.method, &write.path, Some(&write.body), Some(write_id)) {
        Answer::Unknown { reason } => {
            eprintln!(
                "The write's outcome is unknown ({reason}). Run this exact line again with the same token; if the server already applied it, it answers with the original result and writes nothing more:\n  {}",
                rerun_line(api.server().as_str(), write, write_id)
            );
            Err(Failure::Unknown)
        }
        Answer::NotSent { reason } => Err(Failure::Local(reason)),
        Answer::Definite { status, body } => {
            let value = parse(status, &body)?;
            // A 2xx page from something in front of the server is not a write's answer.
            if !value.is_object() {
                return Err(Failure::Local(format!(
                    "{} answered {status} without cardplan's JSON, so this is not cardplan's answer: check the server address",
                    api.server().as_str()
                )));
            }
            Ok(value)
        }
    }
}

/// The full command that sends `write` again: the original server, the resolved target
/// and the write id. It never carries the token.
pub fn rerun_line(server: &str, write: &Write, write_id: &str) -> String {
    let mut args: Vec<String> = vec!["cardplan".into()];
    args.extend(write.rerun.iter().cloned());
    // `--key=value`, so a write id starting with `-` reads back as a value.
    args.extend([
        format!("--server={server}"),
        format!("--write-id={write_id}"),
    ]);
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

    /// A request as sent: method, path, body and write id.
    type Sent = (Method, String, Option<Vec<u8>>, Option<String>);

    struct Fake {
        server: Server,
        answer: Answer,
        sent: RefCell<Vec<Sent>>,
    }

    impl Api for Fake {
        fn send(
            &self,
            method: Method,
            path: &str,
            body: Option<&[u8]>,
            write_id: Option<&str>,
        ) -> Answer {
            self.sent.borrow_mut().push((
                method,
                path.to_owned(),
                body.map(<[u8]>::to_vec),
                write_id.map(str::to_owned),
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
            rerun_line("https://plan.example", &project_write(), "id-1"),
            "cardplan project add demo '--name=示範 計畫' --server=https://plan.example --write-id=id-1"
        );
    }

    #[test]
    fn an_unknown_outcome_is_its_own_failure_and_a_definite_one_is_parsed() {
        let api = fake(Answer::Unknown {
            reason: "the server answered 503".into(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-5"),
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
            send(&api, &project_write(), "id-6").unwrap()["slug"],
            "demo"
        );
        let api = fake(Answer::Definite {
            status: 200,
            body: b"<html>portal</html>".to_vec(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-8"),
            Err(Failure::Local(m)) if m.contains("without cardplan's JSON")
        ));
        let api = fake(Answer::NotSent {
            reason: "bad header".into(),
        });
        assert!(matches!(
            send(&api, &project_write(), "id-7"),
            Err(Failure::Local(_))
        ));
    }
}
