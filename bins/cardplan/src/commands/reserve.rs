//! Reserved numbers: `reserve`, `reserve ls` and `reserve release`.

use super::card::{View, encode, not_cardplan};
use super::{Get, Prepared};
use crate::cli::{Command, ReserveArgs, ReserveCommand};
use crate::client::{Failure, Method};
use crate::output;
use crate::target;
use crate::write::{Media, Write};
use serde_json::{Value, json};

/// `reserve ls`; `None` for any other command.
pub fn view(
    command: &Command,
    default: Option<&str>,
    get: &mut Get<'_>,
) -> Result<Option<View>, Failure> {
    let Command::Reserve(ReserveArgs {
        command: Some(ReserveCommand::Ls { namespace, card }),
        ..
    }) = command
    else {
        return Ok(None);
    };
    let listed = get(&list_path(namespace.as_deref(), card.as_deref(), default)?)?;
    let items = match listed["items"].as_array() {
        Some(items) if items.iter().all(Value::is_object) => items,
        _ => return Err(not_cardplan()),
    };
    Ok(Some(View {
        text: table(items),
        json: listed,
    }))
}

/// The path `reserve ls` reads.
fn list_path(
    namespace: Option<&str>,
    card: Option<&str>,
    default: Option<&str>,
) -> Result<String, Failure> {
    let mut query = Vec::new();
    if let Some(namespace) = namespace {
        query.push(format!("namespace={}", encode(namespace)));
    }
    if let Some(card) = card {
        query.push(format!(
            "card={}",
            encode(&target::card(card, default)?.full())
        ));
    }
    Ok(if query.is_empty() {
        "/api/v1/reservations".to_owned()
    } else {
        format!("/api/v1/reservations?{}", query.join("&"))
    })
}

fn table(items: &[Value]) -> String {
    if items.is_empty() {
        return "No reserved numbers\n".into();
    }
    let at =
        |item: &Value, pointer: &str| output::cell(item.pointer(pointer).unwrap_or(&Value::Null));
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| {
            vec![
                at(i, "/namespace"),
                at(i, "/value"),
                at(i, "/card"),
                at(i, "/reserved_at"),
                at(i, "/released_at"),
            ]
        })
        .collect();
    output::table(
        &["NAMESPACE", "NUMBER", "CARD", "RESERVED", "RELEASED"],
        &rows,
    )
}

/// `reserve` and `reserve release`; `None` for any other command.
pub fn prepare(command: &Command, default: Option<&str>) -> Result<Option<Prepared>, Failure> {
    let Command::Reserve(args) = command else {
        return Ok(None);
    };
    let (w, write) = match &args.command {
        Some(ReserveCommand::Ls { .. }) => unreachable!("run handles reads first"),
        Some(ReserveCommand::Release {
            namespace,
            value,
            write,
        }) => {
            // A URL drops empty, `.` and `..` path segments, so such a request would
            // reach another path; the server takes no such number.
            for part in [namespace, value] {
                if matches!(part.trim(), "" | "." | "..") {
                    return Err(Failure::Local(format!("`{part}` is not a reserved number")));
                }
            }
            (
                Write {
                    method: Method::Post,
                    path: format!(
                        "/api/v1/reservations/{}/{}/release",
                        encode(namespace),
                        encode(value)
                    ),
                    body: b"{}".to_vec(),
                    // After `--`, which the rerun line keeps last, so a number that reads
                    // like a flag stays a number.
                    rerun: vec![
                        "reserve".into(),
                        "release".into(),
                        "--".into(),
                        namespace.clone(),
                        value.clone(),
                    ],
                    content: false,
                    media: Media::Json,
                },
                write,
            )
        }
        None => {
            let (Some(namespace), Some(value), Some(card)) =
                (&args.namespace, &args.value, &args.card)
            else {
                unreachable!("clap requires NAMESPACE, VALUE and --card without a subcommand")
            };
            let card = target::card(card, default)?.full();
            let body = json!({"namespace": namespace, "value": value, "card": card});
            (
                Write {
                    method: Method::Post,
                    path: "/api/v1/reservations".into(),
                    body: serde_json::to_vec(&body).expect("a JSON value serializes"),
                    rerun: vec![
                        "reserve".into(),
                        format!("--card={card}"),
                        "--".into(),
                        namespace.clone(),
                        value.clone(),
                    ],
                    content: false,
                    media: Media::Json,
                },
                &args.write,
            )
        }
    };
    Ok(Some(Prepared::new(w, write)?))
}

/// The line printed after `reserve` or `reserve release`; `None` for any other command.
pub fn done_line(command: &Command, response: &Value) -> Option<String> {
    let Command::Reserve(args) = command else {
        return None;
    };
    let number = format!(
        "{} {}",
        output::cell(&response["namespace"]),
        output::cell(&response["value"])
    );
    Some(match args.command {
        Some(ReserveCommand::Release { .. }) => format!(
            "Released {number} of {} at {}",
            output::cell(&response["card"]),
            output::cell(&response["released_at"])
        ),
        _ => format!("Reserved {number} for {}", output::cell(&response["card"])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;

    fn prepared(args: &[&str]) -> Prepared {
        let cli = Cli::parse_args(args).unwrap();
        prepare(&cli.command, Some("demo")).unwrap().unwrap()
    }

    #[test]
    fn reserve_sends_the_number_for_the_card() {
        let p = prepared(&["cardplan", "reserve", "test", "Rx9-57", "--card", "A1"]);
        assert_eq!(p.write.path, "/api/v1/reservations");
        assert_eq!(p.write.method, Method::Post);
        let body: Value = serde_json::from_slice(&p.write.body).unwrap();
        assert_eq!(
            body,
            json!({"namespace": "test", "value": "Rx9-57", "card": "demo/A1"})
        );
        assert_eq!(
            p.write.rerun,
            ["reserve", "--card=demo/A1", "--", "test", "Rx9-57"]
        );
        // A number may start with a hyphen.
        let p = prepared(&["cardplan", "reserve", "test", "-1", "--card", "other/B2"]);
        let body: Value = serde_json::from_slice(&p.write.body).unwrap();
        assert_eq!(
            (&body["value"], &body["card"]),
            (&json!("-1"), &json!("other/B2"))
        );
    }

    #[test]
    fn reserve_needs_a_namespace_a_number_and_a_card() {
        for args in [
            &["cardplan", "reserve"][..],
            &["cardplan", "reserve", "test"],
            &["cardplan", "reserve", "test", "T-1"],
            &["cardplan", "reserve", "ls", "x"],
        ] {
            assert!(Cli::parse_args(args).is_err(), "{args:?}");
        }
        let cli = Cli::parse_args(["cardplan", "reserve", "test", "T-1", "--card", "a1"]).unwrap();
        assert!(prepare(&cli.command, Some("demo")).is_err());
    }

    /// The words of `line` as the shell reads them; enough for [`crate::write::quote`].
    fn words(line: &str) -> Vec<String> {
        let (mut out, mut word, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
        for c in line.chars() {
            match c {
                '\'' => {
                    quoted = !quoted;
                    any = true;
                }
                ' ' if !quoted => {
                    if any || !word.is_empty() {
                        out.push(std::mem::take(&mut word));
                    }
                    any = false;
                }
                c => word.push(c),
            }
        }
        if any || !word.is_empty() {
            out.push(word);
        }
        out
    }

    #[test]
    fn release_refuses_empty_and_dot_segments_before_sending() {
        for args in [
            ["cardplan", "reserve", "release", "test", "."],
            ["cardplan", "reserve", "release", "test", ".."],
            ["cardplan", "reserve", "release", "..", "x"],
            ["cardplan", "reserve", "release", "test", " "],
            ["cardplan", "reserve", "release", "", "x"],
        ] {
            let cli = Cli::parse_args(args).unwrap();
            let err = prepare(&cli.command, Some("demo")).err();
            assert!(
                matches!(&err, Some(Failure::Local(m)) if m.contains("is not a reserved number")),
                "{args:?}: {err:?}"
            );
        }
        // A dot inside a number is fine.
        let p = prepared(&["cardplan", "reserve", "release", "test", "v1.2"]);
        assert_eq!(p.write.path, "/api/v1/reservations/test/v1.2/release");
    }

    #[test]
    fn rerun_lines_send_the_same_write_whatever_the_number() {
        for args in [
            &["cardplan", "reserve", "--card", "A1", "test", "--", "-h"][..],
            &[
                "cardplan", "reserve", "--card", "A1", "test", "--", "--json",
            ],
            &["cardplan", "reserve", "release", "test", "--", "-V"],
            &["cardplan", "reserve", "release", "test", "x y"],
        ] {
            let p = prepared(args);
            let line = crate::write::rerun_line("http://s", &p.write, "w1", None);
            let again = Cli::parse_args(words(&line)).unwrap_or_else(|e| panic!("{line}: {e}"));
            let q = prepare(&again.command, None).unwrap().unwrap();
            assert_eq!(
                (q.write.path, q.write.body, q.write_id),
                (p.write.path.clone(), p.write.body.clone(), "w1".to_owned()),
                "{line}"
            );
        }
    }

    #[test]
    fn release_names_the_number_in_the_path() {
        let p = prepared(&["cardplan", "reserve", "release", "test", "rx9 57/a"]);
        assert_eq!(
            p.write.path,
            "/api/v1/reservations/test/rx9%2057%2Fa/release"
        );
        assert_eq!(p.write.body, b"{}");
        assert_eq!(
            p.write.rerun,
            ["reserve", "release", "--", "test", "rx9 57/a"]
        );
    }

    #[test]
    fn ls_reads_with_its_filters() {
        assert_eq!(list_path(None, None, None).unwrap(), "/api/v1/reservations");
        assert_eq!(
            list_path(Some("test"), Some("A1"), Some("demo")).unwrap(),
            "/api/v1/reservations?namespace=test&card=demo%2FA1"
        );
        let mut asked = Vec::new();
        let cli = Cli::parse_args(["cardplan", "reserve", "ls", "--namespace", "test"]).unwrap();
        let listed = json!({"items": [
            {"namespace": "test", "value": "Rx9-57", "card": "demo/A1",
             "reserved_at": "2026-12-13T01:00:00.000Z", "released_at": null},
        ]});
        let view = view(&cli.command, None, &mut |path: &str| {
            asked.push(path.to_owned());
            Ok(listed.clone())
        })
        .unwrap()
        .unwrap();
        assert_eq!(asked, ["/api/v1/reservations?namespace=test"]);
        assert!(view.text.contains("Rx9-57"), "{}", view.text);
        assert!(view.text.starts_with("NAMESPACE"), "{}", view.text);
        assert_eq!(table(&[]), "No reserved numbers\n");
    }

    #[test]
    fn done_lines_name_the_number_and_card() {
        let response = json!({"namespace": "test", "value": "Rx9-57", "card": "demo/A1",
                              "reserved_at": "t1", "released_at": "t2"});
        let cli =
            Cli::parse_args(["cardplan", "reserve", "test", "Rx9-57", "--card", "A1"]).unwrap();
        assert_eq!(
            done_line(&cli.command, &response).unwrap(),
            "Reserved test Rx9-57 for demo/A1"
        );
        let cli = Cli::parse_args(["cardplan", "reserve", "release", "test", "rx9-57"]).unwrap();
        assert_eq!(
            done_line(&cli.command, &response).unwrap(),
            "Released test Rx9-57 of demo/A1 at t2"
        );
    }
}
