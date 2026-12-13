use super::*;
use crate::cli::Cli;
use crate::commands::tests::{parse, temp_file};
use std::cell::RefCell;

const PLAN: &str = "/api/v1/plans/demo/round1";

/// Answers the plan read (at version 4) and the listings, and records each read.
struct Server {
    asked: RefCell<Vec<String>>,
}

impl Server {
    fn new() -> Server {
        Server {
            asked: RefCell::new(Vec::new()),
        }
    }

    fn get(&self, path: &str) -> Result<Value, Failure> {
        self.asked.borrow_mut().push(path.to_owned());
        match path.strip_prefix(PLAN) {
            Some("") => Ok(json!({"plan": {"version": 4}})),
            Some("/decisions") => Ok(json!({"decisions": [
                {"id": 11, "ord": 1, "title": "Old", "body": "b", "decided_at": "2026-12-01",
                 "ref": null, "card": "A1", "reopened": false, "superseded_by": 12},
                {"id": 12, "ord": 2, "title": "Now", "body": "b", "decided_at": "2026-12-02",
                 "ref": null, "card": null, "reopened": false, "superseded_by": null},
                {"id": 13, "ord": 3, "title": "Card", "body": "b", "decided_at": null,
                 "ref": null, "card": {"hidden": true}, "reopened": true,
                 "superseded_by": null}
            ]})),
            Some("/milestones") => Ok(json!({"milestones": [
                {"id": 21, "code": "M1", "title": "First", "body": null, "lane": "core",
                 "deps": ["A1", {"hidden": true}, null]},
                {"id": 22, "code": "M2", "title": "Second", "body": null, "lane": null,
                 "deps": []}
            ]})),
            Some("/findings") => Ok(json!({"findings": [
                {"id": 31, "ord": 1, "item": "Pairing", "result": "fail", "said": "drops",
                 "card": "B1"}
            ]})),
            _ => Err(Failure::Local(format!("no answer for {path}"))),
        }
    }
}

fn prepared(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    prepare(&cli.command, Some("demo"), &mut get).map(|p| p.expect("a rows write"))
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

fn local_error<T: std::fmt::Debug>(result: Result<T, Failure>) -> String {
    match result {
        Err(Failure::Local(m)) => m,
        other => panic!("expected a local error, got {other:?}"),
    }
}

fn shown(server: &Server, args: &[&str]) -> View {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    view(&cli.command, Some("demo"), &mut get)
        .unwrap()
        .expect("a listing")
}

#[test]
fn adds_post_the_fields_given_without_a_read() {
    let server = Server::new();
    for (args, path, b, rerun) in [
        (
            vec![
                "decision", "add", "--plan", "round1", "--title", "T", "--body", "B",
            ],
            "/decisions",
            json!({"title": "T", "body": "B"}),
            vec!["decision", "add", "--plan=demo/round1"],
        ),
        (
            vec![
                "decision",
                "add",
                "--plan",
                "demo/round1",
                "--title",
                "T",
                "--body",
                "B",
                "--ref",
                "notes",
            ],
            "/decisions",
            json!({"title": "T", "body": "B", "ref": "notes"}),
            vec!["decision", "add", "--plan=demo/round1"],
        ),
        (
            vec![
                "milestone",
                "add",
                "M3",
                "--plan",
                "round1",
                "--title",
                "T",
                "--lane",
                "core",
                "--dep",
                "A1",
                "--dep",
                "B1",
            ],
            "/milestones",
            json!({"code": "M3", "title": "T", "lane": "core", "deps": ["A1", "B1"]}),
            vec!["milestone", "add", "--plan=demo/round1"],
        ),
        (
            vec![
                "finding", "add", "Pairing", "--plan", "round1", "--result", "fail", "--card", "B1",
            ],
            "/findings",
            json!({"item": "Pairing", "result": "fail", "card": "B1"}),
            vec!["finding", "add", "--plan=demo/round1"],
        ),
    ] {
        let p = prepared(&server, &args).unwrap();
        assert_eq!(p.write.method, Method::Post, "{args:?}");
        assert_eq!(p.write.path, format!("{PLAN}{path}"), "{args:?}");
        assert_eq!(body_of(&p), b, "{args:?}");
        assert_eq!(p.write.rerun, rerun, "{args:?}");
        assert!(p.write.content);
    }
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn edits_patch_the_row_with_the_plan_version() {
    let server = Server::new();
    for (args, path, b) in [
        (
            vec![
                "decision",
                "supersede",
                "11",
                "--plan",
                "round1",
                "--by",
                "12",
            ],
            "/decisions/11",
            json!({"superseded_by": 12, "ifVersion": {"plan": 4}}),
        ),
        (
            vec![
                "milestone",
                "edit",
                "21",
                "--plan",
                "round1",
                "--title",
                "T",
                "--dep",
                "A1",
                "--unset",
                "body",
            ],
            "/milestones/21",
            json!({"title": "T", "deps": ["A1"], "body": null, "ifVersion": {"plan": 4}}),
        ),
        (
            vec![
                "milestone",
                "edit",
                "21",
                "--plan",
                "round1",
                "--unset",
                "deps",
                "--unset",
                "lane",
            ],
            "/milestones/21",
            json!({"deps": [], "lane": null, "ifVersion": {"plan": 4}}),
        ),
        (
            vec![
                "finding", "edit", "31", "--plan", "round1", "--result", "pass", "--unset", "card",
            ],
            "/findings/31",
            json!({"result": "pass", "card": null, "ifVersion": {"plan": 4}}),
        ),
    ] {
        let p = prepared(&server, &args).unwrap();
        assert_eq!(p.write.method, Method::Patch, "{args:?}");
        assert_eq!(p.write.path, format!("{PLAN}{path}"), "{args:?}");
        assert_eq!(body_of(&p), b, "{args:?}");
    }
    assert_eq!(server.asked.borrow().len(), 4);
    // A given version skips the read.
    let p = prepared(
        &server,
        &[
            "finding",
            "edit",
            "31",
            "--plan",
            "round1",
            "--said",
            "s",
            "--if-version",
            "9",
        ],
    )
    .unwrap();
    assert_eq!(body_of(&p), json!({"said": "s", "ifVersion": {"plan": 9}}));
    assert_eq!(
        p.write.rerun,
        ["finding", "edit", "31", "--plan=demo/round1"]
    );
    assert_eq!(server.asked.borrow().len(), 4);
}

#[test]
fn bad_edits_are_refused_before_any_read() {
    let server = Server::new();
    for (args, says) in [
        (
            vec!["milestone", "edit", "21", "--plan", "round1"],
            "name a change",
        ),
        (
            vec![
                "milestone",
                "edit",
                "21",
                "--plan",
                "round1",
                "--unset",
                "title",
            ],
            "only body, lane or deps",
        ),
        (
            vec![
                "milestone",
                "edit",
                "21",
                "--plan",
                "round1",
                "--lane",
                "a",
                "--unset",
                "lane",
            ],
            "set and unset",
        ),
        (
            vec![
                "finding", "edit", "31", "--plan", "round1", "--unset", "said", "--unset", "said",
            ],
            "set and unset",
        ),
        (
            vec![
                "finding", "edit", "31", "--plan", "round1", "--unset", "item",
            ],
            "only said or card",
        ),
    ] {
        let message = local_error(prepared(&server, &args));
        assert!(message.contains(says), "{args:?}: {message}");
    }
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn from_file_sends_the_saved_request() {
    let server = Server::new();
    let file = temp_file(br#"{"superseded_by":12,"ifVersion":{"plan":4}}"#);
    let p = prepared(
        &server,
        &[
            "decision",
            "supersede",
            "11",
            "--plan=demo/round1",
            &format!("--from-file={}", file.display()),
            "--write-id=w1",
        ],
    )
    .unwrap();
    assert_eq!(
        p.write.body,
        br#"{"superseded_by":12,"ifVersion":{"plan":4}}"#
    );
    assert_eq!(p.from_file.as_deref(), Some(file.as_path()));
    assert!(server.asked.borrow().is_empty());
    std::fs::remove_file(file).unwrap();
    for args in [
        vec![
            "decision",
            "add",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
            "--title=T",
        ],
        vec![
            "decision",
            "supersede",
            "1",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
            "--by=2",
        ],
        vec![
            "milestone",
            "add",
            "M1",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
        ],
        vec![
            "milestone",
            "edit",
            "1",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
            "--unset=body",
        ],
        vec![
            "finding",
            "add",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
            "--result=new",
        ],
        vec![
            "finding",
            "edit",
            "1",
            "--plan=p",
            "--from-file=f",
            "--write-id=w",
            "--if-version=1",
        ],
        // --from-file needs --write-id; the fields are required without it.
        vec!["decision", "add", "--plan=p", "--from-file=f"],
        vec!["decision", "add", "--plan=p", "--title=T"],
        vec!["decision", "supersede", "1", "--plan=p"],
        vec!["milestone", "add", "--plan=p", "--title=T"],
        vec!["finding", "add", "I", "--plan=p"],
        vec!["finding", "add", "I", "--plan=p", "--result=passed"],
        vec!["finding", "edit", "1", "--plan=p", "--result=PASS"],
        vec!["decision", "ls"],
    ] {
        let mut all = vec!["cardplan"];
        all.extend(&args);
        assert!(Cli::parse_args(all).is_err(), "{args:?}");
    }
}

#[test]
fn listings_print_ids_and_card_references() {
    let server = Server::new();
    let v = shown(&server, &["decision", "ls", "--plan", "round1"]);
    assert_eq!(v.json["decisions"][0]["id"], 11);
    assert!(v.text.starts_with("ID"), "{}", v.text);
    let lines: Vec<&str> = v.text.lines().collect();
    assert!(lines[1].contains("superseded by 12"), "{}", v.text);
    assert!(
        lines[2].contains("in force") && lines[2].contains(" - "),
        "{}",
        v.text
    );
    assert!(
        lines[3].contains("(a card you cannot read)") && lines[3].contains("reopened"),
        "{}",
        v.text
    );
    let v = shown(&server, &["milestone", "ls", "--plan", "round1"]);
    assert!(
        v.text
            .contains("A1, (a card you cannot read), (no card of the project)"),
        "{}",
        v.text
    );
    let v = shown(&server, &["finding", "ls", "--plan", "demo/round1"]);
    assert!(
        v.text.lines().nth(1).unwrap().contains("fail"),
        "{}",
        v.text
    );
    assert_eq!(
        *server.asked.borrow(),
        [
            format!("{PLAN}/decisions"),
            format!("{PLAN}/milestones"),
            format!("{PLAN}/findings")
        ]
    );
}

#[test]
fn an_answer_without_the_list_is_not_cardplans() {
    let cli = parse(&["finding", "ls", "--plan", "round1"]);
    let mut get = |_: &str| Ok(json!({"plans": []}));
    assert!(matches!(
        view(&cli.command, Some("demo"), &mut get),
        Err(Failure::Local(_))
    ));
}

#[test]
fn done_lines_name_the_row_and_the_version() {
    for (args, response, line) in [
        (
            vec![
                "decision", "add", "--plan", "round1", "--title", "T", "--body", "B",
            ],
            json!({"id": 14, "ord": 4, "version": 5}),
            "Added decision 14 (number 4); plan demo/round1 is at version 5",
        ),
        (
            vec![
                "decision",
                "supersede",
                "11",
                "--plan",
                "round1",
                "--by",
                "12",
            ],
            json!({"id": 12, "ord": 2, "version": 5}),
            "Decision 11 is superseded by decision 12; plan demo/round1 is at version 5",
        ),
        (
            vec![
                "decision",
                "supersede",
                "11",
                "--plan",
                "round1",
                "--from-file",
                "saved.json",
                "--write-id",
                "w1",
            ],
            json!({"id": 11, "ord": 1, "version": 4}),
            "Decision 11 is unchanged; plan demo/round1 is at version 4",
        ),
        (
            vec!["milestone", "add", "M1", "--plan", "round1", "--title", "T"],
            json!({"id": 22, "version": 5}),
            "Added milestone 22; plan demo/round1 is at version 5",
        ),
        (
            vec![
                "finding", "edit", "32", "--plan", "round1", "--result", "pass",
            ],
            json!({"version": 6}),
            "Finding 32 is as given; plan demo/round1 is at version 6",
        ),
        (
            vec![
                "milestone",
                "edit",
                "21",
                "--plan",
                "round1",
                "--title",
                "T",
            ],
            json!({"version": 5}),
            "Milestone 21 is as given; plan demo/round1 is at version 5",
        ),
        (
            vec!["finding", "add", "X", "--plan", "round1", "--result", "new"],
            json!({"id": 32, "ord": 2, "version": 5}),
            "Added finding 32 (number 2); plan demo/round1 is at version 5",
        ),
    ] {
        let cli = parse(&args);
        assert_eq!(
            done_line(&cli.command, &response, Some("demo")).as_deref(),
            Some(line)
        );
    }
}
