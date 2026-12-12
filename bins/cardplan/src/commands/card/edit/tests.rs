use super::*;
use crate::cli::Cli;
use crate::commands::tests::{parse, shell_words, temp_file};
use std::cell::RefCell;

const PRIME: &str = "/api/v1/cards/demo/C4/prime";
const SCHEMAS: &str = "/api/v1/schemas/demo/round1";

/// The card's prime, as the server answers it.
fn primed() -> Value {
    json!({
        "ref": "demo/C4",
        "plan": {"project": "demo", "plan": "round1", "workflow": "merge"},
        "card": {"code": "C4", "title": "Wire it", "fields": {
            "plan": {"_v": 2, "project_id": 1, "plan_id": 3, "lane": "core", "order": 2},
            "type": {"_v": 1, "name": "code"},
            "workflow": {"_v": 4, "state": "open", "claimed": false},
            "lifecycle": {"_v": 1, "archived_at": null, "merged_into": null},
            "links": {"_v": 5, "items": [{"to": "C3", "kind": "start"}]},
            "audit": {"created_at": "2026-12-12T00:00:00.000Z"},
            "demo": {"_v": 3, "model": "Opus 5.5", "tags": ["a"]}
        }},
        "versions": {"plan": 2, "type": 1, "workflow": 4, "lifecycle": 1, "links": 5, "demo": 3, "title": 6}
    })
}

/// The plan's merged schemas.
fn merged() -> Value {
    json!({"schemas": [
        {"name": "demo", "kind": "data", "definition": {"type": "object", "properties": {
            "model": {"type": "string"},
            "count": {"type": "integer"},
            "tags": {"type": "array", "items": {"type": "string"}}
        }}}
    ]})
}

/// Answers reads by path and records them.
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

    fn card() -> Server {
        Server::new(vec![(PRIME, primed()), (SCHEMAS, merged())])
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

/// Prepares `args` against `server`, with `edited` as what the editor saves.
fn edit_with(
    server: &Server,
    args: &[&str],
    edited: Option<Value>,
) -> (Result<Edited, Failure>, Option<Value>) {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    let shown = RefCell::new(None);
    let mut editor = |original: &Value| -> Result<Value, Failure> {
        *shown.borrow_mut() = Some(original.clone());
        Ok(edited.clone().expect("no editor expected"))
    };
    let result =
        prepare(&cli.command, Some("demo"), &mut get, &mut editor).map(|e| e.expect("card edit"));
    (result, shown.into_inner())
}

fn flags(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let mut all = vec!["card", "edit", "C4"];
    all.extend_from_slice(args);
    match edit_with(server, &all, None).0? {
        Edited::Write(p) => Ok(p),
        Edited::Unchanged(_) => panic!("flags always write"),
    }
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

fn local_error(result: Result<Prepared, Failure>) -> String {
    match result {
        Err(Failure::Local(m)) => m,
        other => panic!("expected a local error, got {other:?}"),
    }
}

#[test]
fn flags_patch_the_named_schemas_against_their_versions() {
    let server = Server::card();
    let p = flags(
        &server,
        &[
            "--title=Rewire it",
            "--set=plan.lane=edge",
            "--set=demo.count=2",
        ],
    )
    .unwrap();
    assert_eq!(p.write.method, Method::Patch);
    assert_eq!(p.write.path, "/api/v1/cards/demo/C4");
    assert!(p.write.content);
    // The data schema goes whole: the card's values with the edit applied.
    assert_eq!(
        body_of(&p),
        json!({
            "title": "Rewire it",
            "fields": {
                "plan": {"lane": "edge"},
                "demo": {"model": "Opus 5.5", "tags": ["a"], "count": 2}
            },
            "ifVersion": {"title": 6, "plan": 2, "demo": 3}
        })
    );
    assert_eq!(*server.asked.borrow(), vec![PRIME, SCHEMAS]);
}

#[test]
fn built_in_flags_read_no_schemas() {
    let server = Server::card();
    let p = flags(&server, &["--set=type.name=op", "--unset=plan.order"]).unwrap();
    assert_eq!(
        body_of(&p),
        json!({
            "fields": {"type": {"name": "op"}, "plan": {"order": null}},
            "ifVersion": {"type": 1, "plan": 2}
        })
    );
    assert_eq!(*server.asked.borrow(), vec![PRIME]);
}

#[test]
fn list_items_replace_the_list_and_unset_drops_a_data_field() {
    let server = Server::card();
    let p = flags(
        &server,
        &[
            "--set=demo.tags=x",
            "--set=demo.tags=y",
            "--unset=demo.model",
        ],
    )
    .unwrap();
    assert_eq!(body_of(&p)["fields"], json!({"demo": {"tags": ["x", "y"]}}));
}

#[test]
fn unset_refuses_what_it_cannot_clear() {
    for (arg, says) in [
        ("--unset=type.name", "cannot be cleared"),
        ("--unset=plan.plan_id", "set by the server"),
        ("--unset=plan.width", "has no field width"),
        ("--unset=demo.count", "holds no demo.count"),
        ("--unset=demo", "is not SCHEMA.FIELD"),
        ("--unset=lifecycle.merged_into", "--unmerge"),
    ] {
        let m = local_error(flags(&Server::card(), &[arg]));
        assert!(m.contains(says), "{arg}: {m}");
    }
    let m = local_error(flags(
        &Server::card(),
        &["--set=demo.model=x", "--unset=demo.model"],
    ));
    assert!(m.contains("both set and unset"), "{m}");
}

#[test]
fn schemas_it_does_not_write_are_refused_before_any_read() {
    for (arg, says) in [
        ("--set=workflow.state=done", "status writes"),
        ("--set=links.items=C3", "link add"),
        ("--set=audit.created_by=me", "keeps audit"),
        ("--set=lifecycle.merged_into=C3", "--merged-into"),
        ("--merged-into=C4", "into itself"),
        ("--merged-into=c3", "not a card code"),
    ] {
        let server = Server::card();
        let m = local_error(flags(&server, &[arg]));
        assert!(m.contains(says), "{arg}: {m}");
        assert!(server.asked.borrow().is_empty(), "{arg} read the card");
    }
}

#[test]
fn merging_sends_the_target_force_and_extra_versions() {
    let server = Server::card();
    let p = flags(
        &server,
        &["--merged-into=C3", "--force", "--if-version=workflow=4"],
    )
    .unwrap();
    assert_eq!(
        body_of(&p),
        json!({
            "fields": {"lifecycle": {"merged_into": "C3"}},
            "ifVersion": {"lifecycle": 1, "workflow": 4},
            "force": true
        })
    );
    let p = flags(&Server::card(), &["--unmerge", "--if-version=lifecycle=7"]).unwrap();
    assert_eq!(
        body_of(&p),
        json!({"fields": {"lifecycle": {"merged_into": null}}, "ifVersion": {"lifecycle": 7}})
    );
}

#[test]
fn if_version_flags_are_checked() {
    for (arg, says) in [
        ("--if-version=demo", "is not KEY=V"),
        ("--if-version=Demo=1", "is not KEY=V"),
        ("--if-version=demo=-1", "is not KEY=V"),
    ] {
        let m = local_error(flags(&Server::card(), &["--title=t", arg]));
        assert!(m.contains(says), "{arg}: {m}");
    }
    let m = local_error(flags(
        &Server::card(),
        &["--title=t", "--if-version=title=1", "--if-version=title=2"],
    ));
    assert!(m.contains("given twice"), "{m}");
}

#[test]
fn a_rerun_sends_the_saved_request_without_reads() {
    let first = flags(&Server::card(), &["--set=demo.count=2"]).unwrap();
    let saved = temp_file(&first.write.body);
    let line = write::rerun_line("https://plan.example", &first.write, "id-1", Some(&saved));
    let words = shell_words(&line);
    let words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let cli = Cli::parse_args([&["cardplan"][..], &words].concat()).unwrap();
    let mut no_reads = |path: &str| -> Result<Value, Failure> { panic!("unexpected read {path}") };
    let mut no_editor = |_: &Value| -> Result<Value, Failure> { panic!("no editor on a rerun") };
    let Some(Edited::Write(again)) = prepare(
        &cli.command,
        Some("elsewhere"),
        &mut no_reads,
        &mut no_editor,
    )
    .unwrap() else {
        panic!("a rerun writes")
    };
    assert_eq!(again.write, first.write);
    assert_eq!(again.from_file.as_deref(), Some(saved.as_path()));
    std::fs::remove_file(saved).unwrap();
}

#[test]
fn from_file_takes_no_content_flags() {
    for flag in [
        "--title=t",
        "--set=demo.model=x",
        "--if-version=demo=1",
        "--unmerge",
    ] {
        let all = [
            "cardplan",
            "card",
            "edit",
            "C4",
            "--from-file=f",
            "--write-id=w",
            flag,
        ];
        assert!(Cli::parse_args(all).is_err(), "{flag} was taken");
    }
    let force_alone = ["cardplan", "card", "edit", "C4", "--force"];
    assert!(Cli::parse_args(force_alone).is_err());
}

/// The editor's view of [`primed`].
fn projected() -> Value {
    json!({
        "title": "Wire it",
        "fields": {
            "plan": {"lane": "core", "phase": null, "order": 2},
            "type": {"name": "code"},
            "lifecycle": {"merged_into": null},
            "links": {"items": [{"to": "C3", "kind": "start"}]},
            "demo": {"model": "Opus 5.5", "tags": ["a"]}
        }
    })
}

fn in_editor(edited: Value) -> (Result<Edited, Failure>, Option<Value>) {
    edit_with(&Server::card(), &["card", "edit", "C4"], Some(edited))
}

#[test]
fn the_editor_shows_the_writable_fields_only() {
    let (result, shown) = in_editor(projected());
    assert_eq!(shown, Some(projected()));
    let Ok(Edited::Unchanged(card)) = result else {
        panic!("an unchanged card sends nothing")
    };
    assert_eq!(card, "demo/C4");
}

#[test]
fn the_patch_is_computed_from_the_original() {
    let mut edited = projected();
    edited["title"] = json!("Rewire it");
    // Deleting a built-in field clears it; deleting links clears them; deleting a data
    // schema clears it whole.
    edited["fields"]["plan"] = json!({"order": 3});
    edited["fields"].as_object_mut().unwrap().remove("links");
    edited["fields"].as_object_mut().unwrap().remove("demo");
    edited["fields"]["lifecycle"] = json!({"merged_into": "C3"});
    let (result, _) = in_editor(edited);
    let Ok(Edited::Write(p)) = result else {
        panic!("a change writes")
    };
    assert_eq!(
        body_of(&p),
        json!({
            "title": "Rewire it",
            "fields": {
                "plan": {"lane": null, "order": 3},
                "links": {"items": []},
                "demo": {},
                "lifecycle": {"merged_into": "C3"}
            },
            "ifVersion": {"title": 6, "plan": 2, "links": 5, "demo": 3, "lifecycle": 1}
        })
    );
    assert_eq!(p.write.rerun, vec!["card", "edit", "demo/C4"]);
}

#[test]
fn a_new_data_schema_starts_at_version_zero() {
    let mut edited = projected();
    edited["fields"]["notes"] = json!({"text": "hi"});
    edited["fields"]["plan"]["lane"] = Value::Null;
    let (result, _) = in_editor(edited);
    let Ok(Edited::Write(p)) = result else {
        panic!("a change writes")
    };
    assert_eq!(
        body_of(&p),
        json!({
            "fields": {"notes": {"text": "hi"}, "plan": {"lane": null}},
            "ifVersion": {"notes": 0, "plan": 2}
        })
    );
}

#[test]
fn the_editor_refuses_what_it_cannot_send() {
    let refused = |edited: Value, says: &str| {
        let (result, _) = in_editor(edited);
        match result {
            Err(Failure::Local(m)) => assert!(m.contains(says), "{m}"),
            other => panic!("expected a refusal with {says}, got {other:?}"),
        }
    };
    let mut no_type = projected();
    no_type["fields"].as_object_mut().unwrap().remove("type");
    refused(no_type, "no type.name");
    let mut workflow = projected();
    workflow["fields"]["workflow"] = json!({"state": "done"});
    refused(workflow, "the server keeps");
    let mut extra = projected();
    extra["code"] = json!("C9");
    refused(extra, "`code`");
    refused(json!([]), "not a JSON object");
    let mut no_title = projected();
    no_title["title"] = Value::Null;
    refused(no_title, "no title");
}

#[test]
fn the_editor_takes_no_versions_and_no_hidden_links() {
    let server = Server::card();
    let (result, _) = edit_with(
        &server,
        &["card", "edit", "C4", "--if-version=demo=1"],
        None,
    );
    let Err(Failure::Local(m)) = result else {
        panic!("--if-version alone is refused")
    };
    assert!(m.contains("the editor takes the versions"), "{m}");
    assert!(server.asked.borrow().is_empty());

    let mut hidden = primed();
    hidden["card"]["fields"]["links"]["items"] = json!([{"hidden": true, "kind": "start"}]);
    let server = Server::new(vec![(PRIME, hidden)]);
    let (result, shown) = edit_with(&server, &["card", "edit", "C4"], Some(projected()));
    let Err(Failure::Local(m)) = result else {
        panic!("a hidden link is refused")
    };
    assert!(m.contains("cannot read"), "{m}");
    assert!(shown.is_none(), "the editor opened");
}

#[test]
fn an_answer_without_the_plan_is_not_cardplans() {
    let mut odd = primed();
    odd["plan"] = Value::Null;
    let server = Server::new(vec![(PRIME, odd)]);
    let m = local_error(flags(&server, &["--title=t"]));
    assert!(m.contains("not cardplan's answer"), "{m}");
}
