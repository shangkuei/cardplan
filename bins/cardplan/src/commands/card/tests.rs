use super::*;
use crate::cli::Cli;
use crate::commands::tests::{parse, shell_words, temp_file};
use std::cell::RefCell;

/// The plan's merged schemas, as the server lists them.
fn merged() -> Value {
    json!({"schemas": [
        {"name": "plan", "kind": "builtin", "definition": {}},
        {"name": "demo", "kind": "data", "definition": {"type": "object", "properties": {
            "model": {"type": "string"},
            "count": {"type": "integer"},
            "tags": {"type": "array", "items": {"type": "string"}}
        }}}
    ]})
}

/// A card as the server shows it.
fn shown() -> Value {
    json!({
        "code": "C4", "title": "Wire it",
        "fields": {
            "type": {"name": "code"},
            "workflow": {"state": "open", "claimed": false},
            "links": {"items": [{"to": "C3", "kind": "start"}]},
            "demo": {"model": "Opus 5.5"}
        },
        "versions": {"lifecycle": 2, "links": 5, "workflow": 1, "type": 1, "demo": 3},
        "blocks": [{"ref": "demo/C9", "kind": "finish"}],
        "handled_by": "owner"
    })
}

/// Answers reads from `answers` by path and records them.
struct Server {
    answers: Vec<(&'static str, Value)>,
    asked: RefCell<Vec<String>>,
}

impl Server {
    fn new(answers: Vec<(&'static str, Value)>) -> Server {
        Server {
            answers,
            asked: RefCell::new(Vec::new()),
        }
    }

    fn get(&self, path: &str) -> Result<Value, Failure> {
        self.asked.borrow_mut().push(path.to_owned());
        self.answers
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| Failure::Local(format!("no answer for {path}")))
    }
}

fn prepare_with(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    Ok(prepare(&cli.command, Some("demo"), &mut get)?.expect("a card write"))
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

/// Prints the rerun line of `first`, parses it back and prepares it with no reads.
fn rerun(first: &Prepared, file: Option<&std::path::Path>) -> Prepared {
    let line = write::rerun_line("https://plan.example", &first.write, "id-1", file);
    let words = shell_words(&line);
    let words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let cli = Cli::parse_args([&["cardplan"][..], &words].concat()).unwrap();
    let mut no_reads = |path: &str| -> Result<Value, Failure> { panic!("unexpected read {path}") };
    prepare(&cli.command, Some("moved-elsewhere"), &mut no_reads)
        .unwrap()
        .unwrap()
}

#[test]
fn card_add_types_its_fields_from_the_schemas() {
    let server = Server::new(vec![("/api/v1/schemas/demo/plans/r", merged())]);
    let p = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=Wire it",
            "--type=code",
            "--set=plan.lane=1",
            "--set=plan.order=2.5",
            "--set=demo.count=3",
            "--set=demo.tags=a",
            "--set=demo.tags=b",
            "--set=demo.model=Opus 5.5",
            "--link=C3",
            "--link=D5",
            "--finish",
        ],
    )
    .unwrap();
    assert_eq!(p.write.method, Method::Post);
    assert_eq!(p.write.path, "/api/v1/plans/demo/r/cards");
    assert!(p.write.content);
    assert_eq!(
        body_of(&p),
        json!({"code": "C4", "title": "Wire it", "fields": {
            "type": {"name": "code"},
            "plan": {"lane": "1", "order": 2.5},
            "demo": {"count": 3, "tags": ["a", "b"], "model": "Opus 5.5"},
            "links": {"items": [{"to": "C3", "kind": "start"}, {"to": "D5", "kind": "finish"}]}
        }})
    );
    // The schemas are read once.
    assert_eq!(*server.asked.borrow(), ["/api/v1/schemas/demo/plans/r"]);
    assert_eq!(p.write.rerun, ["card", "add", "--plan=demo/r"]);
}

#[test]
fn card_add_reads_no_schema_for_built_in_fields_only() {
    let server = Server::new(vec![]);
    let p = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--set=plan.phase=read",
        ],
    )
    .unwrap();
    assert_eq!(body_of(&p)["fields"]["plan"], json!({"phase": "read"}));
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn a_card_add_rerun_sends_the_saved_request() {
    let server = Server::new(vec![]);
    let first = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--link=C3",
        ],
    )
    .unwrap();
    let saved = temp_file(&first.write.body);
    let again = rerun(&first, Some(&saved));
    assert_eq!(again.write, first.write);
    assert_eq!(again.from_file.as_deref(), Some(saved.as_path()));
    std::fs::remove_file(saved).unwrap();
}

#[test]
fn card_add_refuses_fields_it_cannot_set() {
    let server = Server::new(vec![("/api/v1/schemas/demo/plans/r", merged())]);
    for (set, said) in [
        ("--set=workflow.state=done", "not set when a card is added"),
        ("--set=audit.created_by=x", "not set when a card is added"),
        (
            "--set=lifecycle.merged_into=C3",
            "not set when a card is added",
        ),
        ("--set=plan.plan_id=1", "set by the server"),
        ("--set=links.items=C3", "use --link"),
        ("--set=type.name=op", "use --type"),
        ("--set=plan.nope=1", "has no field"),
        ("--set=demo.nope=1", "have no field demo.nope"),
        ("--set=demo.count=many", "is not of type integer"),
        ("--set=plan.order=x", "is not of type number"),
        ("--set=demo", "is not SCHEMA.FIELD=VALUE"),
        ("--set=Demo.x=1", "is not SCHEMA.FIELD"),
    ] {
        let err = prepare_with(
            &server,
            &[
                "card",
                "add",
                "C4",
                "--plan=r",
                "--title=t",
                "--type=code",
                set,
            ],
        )
        .unwrap_err();
        assert!(
            matches!(&err, Failure::Local(m) if m.contains(said)),
            "{set}: {err:?}"
        );
    }
    let err = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=code",
            "--set=demo.model=a",
            "--set=demo.model=b",
        ],
    )
    .unwrap_err();
    assert!(matches!(&err, Failure::Local(m) if m.contains("set twice")));
    let err = prepare_with(
        &server,
        &["card", "add", "c4", "--plan=r", "--title=t", "--type=x"],
    )
    .unwrap_err();
    assert!(matches!(&err, Failure::Local(m) if m.contains("not a card code")));
}

#[test]
fn archive_reads_the_lifecycle_version_it_leaves_out() {
    let server = Server::new(vec![("/api/v1/cards/demo/C4", shown())]);
    let p = prepare_with(&server, &["card", "archive", "C4", "--force"]).unwrap();
    assert_eq!(p.write.path, "/api/v1/cards/demo/C4/archive");
    assert_eq!(
        body_of(&p),
        json!({"ifVersion": {"lifecycle": 2}, "force": true})
    );
    assert_eq!(
        p.write.rerun,
        ["card", "archive", "demo/C4", "--force", "--if-version=2"]
    );
    assert_eq!(rerun(&p, None).write, p.write);

    let p = prepare_with(
        &server,
        &["card", "unarchive", "other/C4", "--if-version=7"],
    )
    .unwrap();
    assert_eq!(p.write.path, "/api/v1/cards/other/C4/unarchive");
    assert_eq!(body_of(&p), json!({"ifVersion": {"lifecycle": 7}}));
    assert_eq!(
        server.asked.borrow().len(),
        1,
        "a given version needs no read"
    );
}

#[test]
fn links_are_added_and_removed_against_the_links_version() {
    let server = Server::new(vec![("/api/v1/cards/demo/C4", shown())]);
    let p = prepare_with(&server, &["link", "add", "C4", "D5", "--finish"]).unwrap();
    assert_eq!(
        (p.write.method, p.write.path.as_str()),
        (Method::Post, "/api/v1/cards/demo/C4/links")
    );
    assert_eq!(
        body_of(&p),
        json!({"to": "D5", "kind": "finish", "ifVersion": {"links": 5}})
    );
    assert_eq!(rerun(&p, None).write, p.write);
    let p = prepare_with(&server, &["link", "rm", "C4", "C3", "--if-version=5"]).unwrap();
    assert_eq!(p.write.method, Method::Delete);
    assert_eq!(
        body_of(&p),
        json!({"to": "C3", "kind": "start", "ifVersion": {"links": 5}})
    );
    assert_eq!(rerun(&p, None).write, p.write);
    let err = prepare_with(&server, &["link", "add", "C4", "other/C3"]).unwrap_err();
    assert!(matches!(&err, Failure::Local(m) if m.contains("one project")));
}

#[test]
fn a_write_id_is_checked_before_any_read() {
    let server = Server::new(vec![]);
    for args in [
        &["card", "archive", "C4", "--write-id=a b"][..],
        &["link", "add", "C4", "C3", "--write-id=a b"][..],
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=x",
            "--set=demo.a=1",
            "--write-id=a b",
        ][..],
    ] {
        let err = prepare_with(&server, args).unwrap_err();
        assert!(
            matches!(&err, Failure::Local(m) if m.contains("not a write id")),
            "{args:?}"
        );
    }
    assert!(server.asked.borrow().is_empty());
}

fn view_of(server: &Server, args: &[&str]) -> View {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    view(&cli.command, Some("demo"), &mut get).unwrap().unwrap()
}

#[test]
fn card_ls_filters_one_plan_or_lists_every_plan() {
    let cards = json!({"cards": [{"code": "C4", "title": "Wire it", "readiness": "ready",
        "fields": {"workflow": {"state": "open"}, "type": {"name": "code"}}}]});
    let server = Server::new(vec![
        (
            "/api/v1/plans/demo/r/cards?state=open&type=code&readiness=ready&f.demo.model=Opus%205.5",
            cards.clone(),
        ),
        (
            "/api/v1/plans?project=demo",
            json!({"plans": [{"slug": "r"}, {"slug": "s"}]}),
        ),
        ("/api/v1/plans/demo/r/cards", cards.clone()),
        ("/api/v1/plans/demo/s/cards", json!({"cards": []})),
    ]);
    let v = view_of(
        &server,
        &[
            "card",
            "ls",
            "--plan=r",
            "--state=open",
            "--type=code",
            "--ready",
            "--where=demo.model=Opus 5.5",
        ],
    );
    assert_eq!(
        v.text,
        "PLAN  CARD  STATE  TYPE  READINESS  TITLE\nr     C4    open   code  ready      Wire it\n"
    );
    let v = view_of(&server, &["card", "ls"]);
    assert_eq!(v.json["cards"].as_array().unwrap().len(), 1);
    assert_eq!(v.json["cards"][0]["plan"], "r");
}

#[test]
fn card_ls_marks_archived_and_merged_cards() {
    let card = |code: &str, lifecycle: Value| {
        json!({"code": code, "title": "t", "readiness": "ready",
            "fields": {"workflow": {"state": "open"}, "type": {"name": "code"},
                "lifecycle": lifecycle}})
    };
    let server = Server::new(vec![(
        "/api/v1/plans/demo/r/cards",
        json!({"cards": [
            card("A1", json!({"archived_at": "2026-12-12T00:00:00Z"})),
            card("A2", json!({"merged_into": "A1"})),
            card("A3", json!({"archived_at": null})),
        ]}),
    )]);
    let v = view_of(&server, &["card", "ls", "--plan=r"]);
    assert!(v.text.contains("A1    open (archived)"), "{}", v.text);
    assert!(v.text.contains("A2    open (merged)"), "{}", v.text);
    assert!(v.text.contains("A3    open  "), "{}", v.text);
}

#[test]
fn across_plans_a_plan_that_refuses_a_where_value_is_skipped() {
    let mut get = |path: &str| -> Result<Value, Failure> {
        match path {
            "/api/v1/plans?project=demo" => Ok(json!({"plans": [{"slug": "r"}, {"slug": "s"}]})),
            "/api/v1/plans/demo/r/cards?f.demo.count=x" => Err(Failure::Api {
                status: 422,
                body: json!({"code": "field_invalid", "detail": {"path": "?f.demo.count"}}),
            }),
            "/api/v1/plans/demo/s/cards?f.demo.count=x" => Ok(json!({"cards": []})),
            other => panic!("unexpected read {other}"),
        }
    };
    let cli = parse(&["card", "ls", "--where=demo.count=x"]);
    assert!(view(&cli.command, Some("demo"), &mut get).is_ok());
    // With --plan the refusal stands.
    let cli = parse(&["card", "ls", "--plan=r", "--where=demo.count=x"]);
    assert!(view(&cli.command, Some("demo"), &mut get).is_err());
}

#[test]
fn a_plan_listing_with_a_bad_slug_is_not_cardplans() {
    for plans in [json!([{"slug": "r"}, {}]), json!([{"slug": "Bad/X"}])] {
        let server = Server::new(vec![(
            "/api/v1/plans?project=demo",
            json!({ "plans": plans }),
        )]);
        let mut get = |p: &str| server.get(p);
        let cli = parse(&["card", "ls"]);
        let Err(Failure::Local(m)) = view(&cli.command, Some("demo"), &mut get) else {
            panic!("{plans} must be refused");
        };
        assert!(m.contains("not cardplan's answer"), "{m}");
    }
}

#[test]
fn where_takes_a_bare_code_for_card_references() {
    let server = Server::new(vec![]);
    let mut get = |p: &str| server.get(p);
    let cli = parse(&["card", "ls", "--plan=r", "--where=links.start=demo/C3"]);
    let Err(Failure::Local(m)) = view(&cli.command, Some("demo"), &mut get) else {
        panic!("PROJECT/CODE must be refused");
    };
    assert!(m.contains("card code"), "{m}");
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn numbers_keep_the_digits_given() {
    assert_eq!(
        typed("9007199254740993", ScalarType::Number, "p")
            .unwrap()
            .to_string(),
        "9007199254740993"
    );
    assert_eq!(
        typed("18446744073709551615", ScalarType::Integer, "p")
            .unwrap()
            .to_string(),
        "18446744073709551615"
    );
    assert_eq!(typed("1.5", ScalarType::Number, "p").unwrap(), json!(1.5));
    for whole in ["1.0", "1e2"] {
        assert!(typed(whole, ScalarType::Integer, "p").is_ok(), "{whole}");
    }
    for (bad, ty) in [
        ("1.5", ScalarType::Integer),
        (" 1", ScalarType::Integer),
        ("NaN", ScalarType::Number),
        ("1x", ScalarType::Number),
    ] {
        assert!(typed(bad, ty, "p").is_err(), "{bad:?}");
    }
}

#[test]
fn card_show_marks_an_archived_card() {
    let mut card = shown();
    card["fields"]["lifecycle"] =
        json!({"archived_at": "2026-12-12T00:00:00Z", "merged_into": "C3"});
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(
        v.text
            .contains("state: open (archived, merged)  type: code"),
        "{}",
        v.text
    );
}

#[test]
fn a_version_the_card_never_wrote_is_zero() {
    let mut card = shown();
    card["versions"]
        .as_object_mut()
        .unwrap()
        .remove("lifecycle");
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let p = prepare_with(&server, &["card", "archive", "C4"]).unwrap();
    assert_eq!(body_of(&p), json!({"ifVersion": {"lifecycle": 0}}));
    let server = Server::new(vec![("/api/v1/cards/demo/C4", json!("<html>"))]);
    let Err(Failure::Local(m)) = prepare_with(&server, &["card", "archive", "C4"]) else {
        panic!("an answer that is not a card must be refused");
    };
    assert!(m.contains("not cardplan's answer"), "{m}");
    // A card answer needs both its versions and its fields.
    let mut no_fields = shown();
    no_fields.as_object_mut().unwrap().remove("fields");
    let server = Server::new(vec![("/api/v1/cards/demo/C4", no_fields)]);
    assert!(prepare_with(&server, &["card", "archive", "C4"]).is_err());
}

#[test]
fn card_show_prints_state_links_and_fields() {
    let server = Server::new(vec![("/api/v1/cards/demo/C4", shown())]);
    let v = view_of(&server, &["card", "show", "C4"]);
    for line in [
        "demo/C4  Wire it",
        "state: open  type: code\n",
        "links: v5\n  start C3",
        "blocks:\n  finish demo/C9",
        "[demo] v3\n  model: Opus 5.5",
    ] {
        assert!(v.text.contains(line), "{line:?} in\n{}", v.text);
    }
}

#[test]
fn listings_refuse_an_answer_that_is_not_cardplans() {
    let server = Server::new(vec![
        ("/api/v1/cards/demo/C4", json!("<html>")),
        ("/api/v1/plans/demo/r/cards", json!({"items": []})),
    ]);
    let cli = parse(&["card", "show", "C4"]);
    let mut get = |path: &str| server.get(path);
    assert!(view(&cli.command, Some("demo"), &mut get).is_err());
    let cli = parse(&["card", "ls", "--plan=r"]);
    assert!(view(&cli.command, Some("demo"), &mut get).is_err());
}

#[test]
fn card_show_says_when_what_it_blocks_is_unknown() {
    let mut card = shown();
    card["blocks"] = Value::Null;
    card["fields"]["demo"] = json!({"model": "a\u{1b}[2Jb"});
    card["fields"]["lifecycle"] = json!({"merged_into": {"hidden": true}});
    card["fields"]["links"]["items"] = json!([{"to": null, "kind": "start"}]);
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(v.text.contains("blocks: unknown"), "{}", v.text);
    assert!(v.text.contains("model: a?[2Jb"), "{}", v.text);
    assert!(
        v.text.contains("merged_into: (a card you cannot read)"),
        "{}",
        v.text
    );
    assert!(
        v.text.contains("start (no card of the project)"),
        "{}",
        v.text
    );
}

#[test]
fn listing_every_plan_skips_one_that_does_not_index_the_field() {
    let server = Server::new(vec![
        (
            "/api/v1/plans?project=demo",
            json!({"plans": [{"slug": "r"}, {"slug": "s"}]}),
        ),
        (
            "/api/v1/plans/demo/r/cards?f.demo.model=x",
            json!({"cards": [{"code": "C4"}]}),
        ),
    ]);
    let cli = parse(&["card", "ls", "--where=demo.model=x"]);
    let mut get = |path: &str| {
        if path.starts_with("/api/v1/plans/demo/s/") {
            return Err(Failure::Api {
                status: 400,
                body: json!({"code": "field_not_indexed"}),
            });
        }
        server.get(path)
    };
    let v = view(&cli.command, Some("demo"), &mut get).unwrap().unwrap();
    assert_eq!(v.json["cards"].as_array().unwrap().len(), 1);
    // With --plan the refusal is the answer.
    let cli = parse(&["card", "ls", "--plan=s", "--where=demo.model=x"]);
    assert!(view(&cli.command, Some("demo"), &mut get).is_err());
    // A field no plan indexes is an error, not an empty table.
    let cli = parse(&["card", "ls", "--where=demo.typo=x"]);
    let mut none = |path: &str| {
        if path.contains("/cards") {
            return Err(Failure::Api {
                status: 400,
                body: json!({"code": "field_not_indexed"}),
            });
        }
        server.get(path)
    };
    assert!(view(&cli.command, Some("demo"), &mut none).is_err());
}

#[test]
fn a_bad_link_code_is_refused_before_the_schemas_are_read() {
    let server = Server::new(vec![]);
    let err = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=x",
            "--set=demo.a=1",
            "--link=c3",
        ],
    )
    .unwrap_err();
    assert!(matches!(&err, Failure::Local(m) if m.contains("not a card code")));
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn every_set_is_checked_before_the_schemas_are_read() {
    let server = Server::new(vec![]);
    let err = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=x",
            "--set=demo.a=1",
            "--set=type.name=y",
        ],
    )
    .unwrap_err();
    assert!(matches!(&err, Failure::Local(m) if m.contains("--type")));
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn built_in_values_are_typed_before_the_schemas_are_read() {
    let add = |sets: &[&str]| {
        let server = Server::new(vec![]);
        let mut args = vec!["card", "add", "C4", "--plan=r", "--title=t", "--type=x"];
        args.extend_from_slice(sets);
        let err = prepare_with(&server, &args).unwrap_err();
        assert!(server.asked.borrow().is_empty());
        err
    };
    let err = add(&["--set=risk.level=x", "--set=plan.order=abc"]);
    assert!(matches!(&err, Failure::Local(m) if m.contains("not of type")));
    let err = add(&[
        "--set=risk.level=x",
        "--set=plan.lane=a",
        "--set=plan.lane=b",
    ]);
    assert!(matches!(&err, Failure::Local(m) if m.contains("set twice")));
}

#[test]
fn a_merged_answer_without_schemas_is_not_cardplans() {
    let server = Server::new(vec![("/api/v1/schemas/demo/plans/r", json!({"ok": true}))]);
    let err = prepare_with(
        &server,
        &[
            "card",
            "add",
            "C4",
            "--plan=r",
            "--title=t",
            "--type=x",
            "--set=risk.level=x",
        ],
    )
    .unwrap_err();
    assert!(
        matches!(&err, Failure::Local(m) if m.contains("not cardplan's answer")),
        "{err:?}"
    );
}

#[test]
fn card_show_prints_no_empty_links_line() {
    let mut card = shown();
    card["fields"]["links"]["items"] = json!([]);
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card.clone())]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(v.text.contains("links: v5\n"), "{}", v.text);
    assert!(!v.text.contains("links: v5\n\n"), "{}", v.text);

    card["versions"].as_object_mut().unwrap().remove("links");
    card["fields"]["links"]["items"] = json!([{"kind": "start", "to": "C3"}]);
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(v.text.contains("links:\n  start C3"), "{}", v.text);
}

#[test]
fn card_show_names_hidden_and_missing_targets() {
    let mut card = shown();
    card["fields"]["links"]["items"] =
        json!([{"kind": "start", "hidden": true}, {"kind": "finish", "to": null}]);
    card["blocks"] = json!([{"kind": "start", "hidden": true}]);
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(
        v.text
            .contains("  start (a card you cannot read)\n  finish (no card of the project)\n"),
        "{}",
        v.text
    );
    assert!(
        v.text
            .contains("blocks:\n  start (a card you cannot read)\n"),
        "{}",
        v.text
    );
}

#[test]
fn a_where_field_is_given_once() {
    let server = Server::new(vec![]);
    let mut get = |p: &str| server.get(p);
    let cli = parse(&[
        "card",
        "ls",
        "--plan=r",
        "--where=demo.model=a",
        "--where=demo.model=b",
    ]);
    let Err(err) = view(&cli.command, Some("demo"), &mut get) else {
        panic!("a repeated --where must be refused");
    };
    assert!(
        matches!(&err, Failure::Local(m) if m.contains("twice")),
        "{err:?}"
    );
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn card_show_leaves_out_store_ids() {
    let mut card = shown();
    card["fields"]["plan"] = json!({"plan_id": 7, "project_id": 3, "lane": "a"});
    let server = Server::new(vec![("/api/v1/cards/demo/C4", card)]);
    let v = view_of(&server, &["card", "show", "C4"]);
    assert!(
        v.text.contains("lane: a") && !v.text.contains("plan_id"),
        "{}",
        v.text
    );
}

#[test]
fn a_listing_with_a_card_that_is_not_an_object_is_refused() {
    let server = Server::new(vec![(
        "/api/v1/plans/demo/r/cards",
        json!({"cards": ["x"]}),
    )]);
    let cli = parse(&["card", "ls", "--plan=r"]);
    let mut get = |path: &str| server.get(path);
    assert!(view(&cli.command, Some("demo"), &mut get).is_err());
}

#[test]
fn done_lines_name_the_resolved_card() {
    let cli = parse(&["card", "archive", "C4"]);
    assert_eq!(
        done_line(&cli.command, &json!({}), Some("demo")).unwrap(),
        "Archived demo/C4"
    );
    let cli = parse(&[
        "card",
        "add",
        "C4",
        "--plan=other/r",
        "--title=t",
        "--type=x",
    ]);
    assert_eq!(
        done_line(&cli.command, &json!({"code": "C4"}), Some("demo")).unwrap(),
        "Added card other/C4"
    );
}
