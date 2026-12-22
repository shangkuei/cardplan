use super::*;
use crate::commands::tests::{parse, temp_file};
use std::cell::RefCell;

/// Answers the listing of two groups, and records each read.
#[derive(Default)]
struct Server {
    asked: RefCell<Vec<String>>,
}

impl Server {
    fn get(&self, path: &str) -> Value {
        self.asked.borrow_mut().push(path.to_owned());
        json!({"groups": [
            {"id": 1, "dimension": "cycle", "key": "2026-w51", "title": "Week 51", "body": null,
             "order": 1, "starts_on": "2026-12-14", "ends_on": "2026-12-20", "closed": true,
             "closed_at": "2026-12-21T01:00:00Z", "projects": ["demo", "other"], "version": 3},
            {"id": 2, "dimension": "cycle", "key": "2026-w52", "title": "Week 52", "body": null,
             "order": 2, "starts_on": null, "ends_on": null, "closed": false,
             "closed_at": null, "projects": ["demo"], "version": 7}
        ]})
    }
}

fn prepared(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let mut get = |path: &str| Ok(server.get(path));
    prepare(&parse(args).command, Some("demo"), &mut get).map(|p| p.expect("a group write"))
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

#[test]
fn add_posts_the_fields_given_without_a_read() {
    let server = Server::default();
    for (args, b) in [
        (
            vec!["group", "add", "cycle", "2026-w52", "--title=T"],
            // The default project, as nothing else names one.
            json!({"dimension": "cycle", "key": "2026-w52", "title": "T", "projects": ["demo"]}),
        ),
        (
            vec![
                "group",
                "add",
                "cycle",
                "2026-w52",
                "--title=T",
                "--project=a",
                "--project=b",
                "--body=B",
                "--from=2026-12-21",
                "--to=2026-12-27",
                "--order=4",
            ],
            json!({"dimension": "cycle", "key": "2026-w52", "title": "T", "body": "B",
                   "projects": ["a", "b"], "starts_on": "2026-12-21",
                   "ends_on": "2026-12-27", "order": 4}),
        ),
    ] {
        let p = prepared(&server, &args).unwrap();
        assert_eq!(p.write.method, Method::Post);
        assert_eq!(p.write.path, "/api/v1/groups");
        assert_eq!(body_of(&p), b);
        assert_eq!(p.write.rerun, ["group", "add"]);
        assert!(p.write.content);
    }
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn edit_patches_the_group_with_its_version() {
    let server = Server::default();
    for (args, b) in [
        (
            vec!["group", "edit", "2", "--close"],
            json!({"closed": true, "ifVersion": {"group": 7}}),
        ),
        (
            vec!["group", "edit", "2", "--reopen", "--title=T", "--order=1"],
            json!({"closed": false, "title": "T", "order": 1, "ifVersion": {"group": 7}}),
        ),
        (
            vec![
                "group",
                "edit",
                "2",
                "--project=demo",
                "--project=other",
                "--from=2026-12-21",
                "--unset=to",
                "--unset=body",
            ],
            json!({"projects": ["demo", "other"], "starts_on": "2026-12-21", "ends_on": null,
                   "body": null, "ifVersion": {"group": 7}}),
        ),
    ] {
        let p = prepared(&server, &args).unwrap();
        assert_eq!(p.write.method, Method::Patch, "{args:?}");
        assert_eq!(p.write.path, "/api/v1/groups/2", "{args:?}");
        assert_eq!(body_of(&p), b, "{args:?}");
        assert_eq!(p.write.rerun, ["group", "edit", "2"]);
    }
    assert_eq!(*server.asked.borrow(), ["/api/v1/groups"; 3]);
    // A given version skips the read.
    let args = ["group", "edit", "2", "--close", "--if-version=9"];
    let p = prepared(&server, &args).unwrap();
    assert_eq!(body_of(&p)["ifVersion"], json!({"group": 9}));
    assert_eq!(server.asked.borrow().len(), 3);
}

#[test]
fn bad_edits_are_refused_here() {
    let server = Server::default();
    let refused = |args: &[&str]| match prepared(&server, args) {
        Err(Failure::Local(m)) => m,
        other => panic!("{args:?}: expected a local error, got {:?}", other.is_ok()),
    };
    for (args, says) in [
        (vec!["group", "edit", "2"], "name a change"),
        (
            vec!["group", "edit", "2", "--unset=title"],
            "only body, from or to",
        ),
        (
            vec!["group", "edit", "2", "--to=2026-12-27", "--unset=to"],
            "to is set and unset",
        ),
        (
            vec!["group", "edit", "2", "--project=No Slug"],
            "not a project slug",
        ),
    ] {
        let message = refused(&args);
        assert!(message.contains(says), "{args:?}: {message}");
    }
    let bad_id = ["group", "edit", "2", "--close", "--write-id=a b"];
    assert!(prepared(&server, &bad_id).is_err());
    assert!(server.asked.borrow().is_empty());
    assert!(refused(&["group", "edit", "5", "--close"]).contains("no group 5"));
    // A new group needs a project from somewhere.
    let mut none = |_: &str| -> Result<Value, Failure> { panic!("a read") };
    let add = parse(&["group", "add", "cycle", "k", "--title=T"]);
    assert!(prepare(&add.command, None, &mut none).is_err());
}

#[test]
fn a_missing_or_clashing_argument_does_not_parse() {
    for args in [
        vec!["add", "cycle", "k"],
        vec!["add", "cycle", "--title=T"],
        vec!["add", "--from-file=f"],
        vec!["add", "--from-file=f", "--write-id=w", "--title=T"],
        vec!["edit", "2", "--close", "--reopen"],
        vec!["edit", "2", "--from-file=f", "--write-id=w", "--title=T"],
        vec!["edit", "2", "--from-file=f", "--write-id=w", "--close"],
    ] {
        let all = ["cardplan", "group"].into_iter().chain(args.clone());
        assert!(crate::cli::Cli::parse_args(all).is_err(), "{args:?}");
    }
}

#[test]
fn from_file_sends_the_saved_request() {
    for args in [
        vec!["group", "add", "--from-file=f", "--write-id=w"],
        vec!["group", "edit", "2", "--from-file=f", "--write-id=w"],
    ] {
        parse(&args);
    }
    let server = Server::default();
    let file = temp_file(br#"{"closed":true,"ifVersion":{"group":7}}"#);
    let from = format!("--from-file={}", file.display());
    let p = prepared(&server, &["group", "edit", "2", &from, "--write-id=w1"]).unwrap();
    assert_eq!(p.write.body, br#"{"closed":true,"ifVersion":{"group":7}}"#);
    assert_eq!(p.from_file.as_deref(), Some(file.as_path()));
    let mut none = |_: &str| -> Result<Value, Failure> { panic!("a read") };
    let add = parse(&["group", "add", &from, "--write-id=w1"]);
    let p = prepare(&add.command, None, &mut none).unwrap().unwrap();
    assert_eq!(p.write.path, "/api/v1/groups");
    assert_eq!(p.write.body, br#"{"closed":true,"ifVersion":{"group":7}}"#);
    assert_eq!(p.write.rerun, ["group", "add"]);
    assert!(server.asked.borrow().is_empty());
    std::fs::remove_file(file).unwrap();
}

#[test]
fn the_listing_asks_for_what_is_named_and_shows_each_group() {
    let server = Server::default();
    let shown = |args: &[&str]| {
        let mut get = |path: &str| Ok(server.get(path));
        view(&parse(args).command, &mut get).unwrap().unwrap().text
    };
    let text = shown(&["group", "ls"]);
    let lines: Vec<Vec<&str>> = text
        .lines()
        .map(|l| {
            l.split("  ")
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect()
        })
        .collect();
    assert_eq!(
        lines,
        [
            vec![
                "ID",
                "DIMENSION",
                "ORDER",
                "KEY",
                "TITLE",
                "FROM",
                "TO",
                "STATE",
                "PROJECTS"
            ],
            vec![
                "1",
                "cycle",
                "1",
                "2026-w51",
                "Week 51",
                "2026-12-14",
                "2026-12-20",
                "closed",
                "demo, other"
            ],
            vec![
                "2", "cycle", "2", "2026-w52", "Week 52", "-", "-", "open", "demo"
            ],
        ]
    );
    shown(&["group", "ls", "cycle", "--project=other"]);
    assert_eq!(
        *server.asked.borrow(),
        [
            "/api/v1/groups",
            "/api/v1/groups?dimension=cycle&project=other"
        ]
    );
}

#[test]
fn an_empty_listing_and_another_servers_answer() {
    let cli = parse(&["group", "ls"]);
    let mut empty = |_: &str| Ok(json!({"groups": []}));
    let shown = view(&cli.command, &mut empty).unwrap().unwrap();
    assert_eq!(shown.text, "No groups\n");
    let mut other = |_: &str| Ok(json!({}));
    assert!(view(&cli.command, &mut other).is_err());
}
