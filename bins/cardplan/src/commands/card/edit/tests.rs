use super::*;
use crate::cli::Cli;
use crate::commands::tests::{parse, shell_words, temp_file};
use std::cell::RefCell;

const PRIME: &str = "/api/v1/cards/demo/C4/prime";
const SCHEMAS: &str = "/api/v1/schemas/demo/plans/round1";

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

/// An editor that runs `edit` on the original, or one that is not set.
struct Fake<F> {
    set: bool,
    edit: F,
}

impl<F: FnMut(&Value) -> Result<Saved, Failure>> Editor for Fake<F> {
    fn ready(&self) -> Result<(), Failure> {
        if self.set {
            Ok(())
        } else {
            Err(Failure::Local("EDITOR is not set".into()))
        }
    }

    fn edit(&mut self, original: &Value) -> Result<Saved, Failure> {
        (self.edit)(original)
    }
}

/// What `edit_with` saw: the result, what the editor showed, and its file.
struct Run {
    result: Result<Edited, Failure>,
    shown: Option<Value>,
    file: Option<std::path::PathBuf>,
}

/// Prepares `args` against `server`, with `edited` as what the editor saves.
fn edit_with(server: &Server, args: &[&str], edited: Option<Value>) -> Run {
    let cli = parse(args);
    let mut get = |path: &str| server.get(path);
    let shown = RefCell::new(None);
    let file = RefCell::new(None);
    let edit = |original: &Value| -> Result<Saved, Failure> {
        *shown.borrow_mut() = Some(original.clone());
        let value = edited.clone().expect("no editor expected");
        let path = temp_file(&serde_json::to_vec(&value).unwrap());
        *file.borrow_mut() = Some(path.clone());
        Ok(Saved { value, file: path })
    };
    let result = prepare(
        &cli.command,
        Some("demo"),
        &mut get,
        &mut Fake { set: true, edit },
    )
    .map(|e| e.expect("card edit"));
    Run {
        result,
        shown: shown.into_inner(),
        file: file.into_inner(),
    }
}

fn flags(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let mut all = vec!["card", "edit", "C4"];
    all.extend_from_slice(args);
    match edit_with(server, &all, None).result? {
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
    let mut no_editor = Fake {
        set: true,
        edit: |_: &Value| -> Result<Saved, Failure> { panic!("no editor on a rerun") },
    };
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
        "--force",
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
    let force_unmerge = ["cardplan", "card", "edit", "C4", "--force", "--unmerge"];
    assert!(Cli::parse_args(force_unmerge).is_err());
    let server = Server::card();
    let m = local_error(flags(&server, &["--force", "--title=t"]));
    assert!(m.contains("--force goes with --merged-into"), "{m}");
    assert!(server.asked.borrow().is_empty());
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

fn in_editor(edited: Value) -> Run {
    edit_with(&Server::card(), &["card", "edit", "C4"], Some(edited))
}

/// The patch an accepted edit sends; its file is kept until the server takes it.
fn sent(run: Run) -> Value {
    let Ok(Edited::Write(p)) = run.result else {
        panic!("a change writes, got {:?}", run.result)
    };
    let file = run.file.unwrap();
    assert!(file.exists(), "the edit's file is gone before the write");
    assert_eq!(p.edit_file.as_deref(), Some(file.as_path()));
    std::fs::remove_file(file).unwrap();
    body_of(&p)
}

/// The refusal of an edit; its file is kept and named.
fn refused_edit(run: Run) -> String {
    let Err(Failure::Local(m)) = run.result else {
        panic!("expected a refusal, got {:?}", run.result)
    };
    let file = run.file.expect("the editor ran");
    assert!(file.exists(), "the refused edit's file is gone");
    assert!(m.contains(&file.display().to_string()), "{m}");
    std::fs::remove_file(file).unwrap();
    m
}

#[test]
fn the_editor_shows_the_writable_fields_only() {
    let run = in_editor(projected());
    assert_eq!(run.shown, Some(projected()));
    assert!(!run.file.unwrap().exists());
    let Ok(Edited::Unchanged(card)) = run.result else {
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
    let run = in_editor(edited);
    let Ok(Edited::Write(p)) = &run.result else {
        panic!("a change writes")
    };
    assert_eq!(p.write.rerun, vec!["card", "edit", "demo/C4"]);
    assert_eq!(
        sent(run),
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
}

#[test]
fn a_new_data_schema_starts_at_version_zero() {
    let mut edited = projected();
    edited["fields"]["notes"] = json!({"text": "hi"});
    edited["fields"]["plan"]["lane"] = Value::Null;
    assert_eq!(
        sent(in_editor(edited)),
        json!({
            "fields": {"notes": {"text": "hi"}, "plan": {"lane": null}},
            "ifVersion": {"notes": 0, "plan": 2}
        })
    );
}

#[test]
fn the_editor_refuses_what_it_cannot_send() {
    let refused = |edited: Value, says: &str| {
        let m = refused_edit(in_editor(edited));
        assert!(m.contains(says), "{m}");
    };
    let mut no_type = projected();
    no_type["fields"].as_object_mut().unwrap().remove("type");
    refused(no_type, "no type.name");
    let mut workflow = projected();
    workflow["fields"]["workflow"] = json!({"state": "done"});
    refused(workflow, "the server keeps");
    let mut itself = projected();
    itself["fields"]["lifecycle"]["merged_into"] = json!("C4");
    refused(itself, "into itself");
    let mut not_object = projected();
    not_object["fields"]["demo"] = json!("x");
    refused(not_object, "demo that is not an object");
    let mut extra = projected();
    extra["code"] = json!("C9");
    refused(extra, "`code`");
    refused(json!([]), "not a JSON object");
    let mut no_title = projected();
    no_title["title"] = Value::Null;
    refused(no_title, "no title");
    let mut links = projected();
    links["fields"]["links"] = json!({"item": []});
    refused(links, "links other than");
    let mut links = projected();
    links["fields"]["links"] = json!([]);
    refused(links, "links other than");
    let mut links = projected();
    links["fields"]["links"] = json!({"items": null});
    refused(links, "without an items list");
}

#[test]
fn the_editor_takes_no_versions_and_no_hidden_links() {
    let server = Server::card();
    let run = edit_with(
        &server,
        &["card", "edit", "C4", "--if-version=demo=1"],
        None,
    );
    let Err(Failure::Local(m)) = run.result else {
        panic!("--if-version alone is refused")
    };
    assert!(m.contains("the editor takes the versions"), "{m}");
    assert!(server.asked.borrow().is_empty());

    let mut hidden = primed();
    hidden["card"]["fields"]["links"]["items"] = json!([{"hidden": true, "kind": "start"}]);
    let server = Server::new(vec![(PRIME, hidden), (SCHEMAS, merged())]);
    let run = edit_with(&server, &["card", "edit", "C4"], Some(projected()));
    let Err(Failure::Local(m)) = run.result else {
        panic!("a hidden link is refused")
    };
    assert!(m.contains("cannot read"), "{m}");
    assert!(run.shown.is_none(), "the editor opened");
}

#[test]
fn a_link_to_no_card_shows_and_can_be_deleted() {
    let mut dangling = primed();
    dangling["card"]["fields"]["links"]["items"] =
        json!([{"to": null, "kind": "start"}, {"to": "C3", "kind": "finish"}]);
    let server = || Server::new(vec![(PRIME, dangling.clone()), (SCHEMAS, merged())]);
    let mut original = projected();
    original["fields"]["links"]["items"] =
        json!([{"to": null, "kind": "start"}, {"to": "C3", "kind": "finish"}]);

    // Left as it is, the rest of the card can change.
    let mut retitled = original.clone();
    retitled["title"] = json!("Rewire it");
    let run = edit_with(&server(), &["card", "edit", "C4"], Some(retitled));
    assert_eq!(run.shown.as_ref(), Some(&original));
    assert_eq!(
        sent(run),
        json!({"title": "Rewire it", "ifVersion": {"title": 6}})
    );

    let mut dropped = original.clone();
    dropped["fields"]["links"]["items"] = json!([{"to": "C3", "kind": "finish"}]);
    let run = edit_with(&server(), &["card", "edit", "C4"], Some(dropped));
    assert_eq!(
        sent(run)["fields"],
        json!({"links": {"items": [{"to": "C3", "kind": "finish"}]}})
    );

    // Changing the links while keeping it would send it back.
    let mut kept = original.clone();
    kept["fields"]["links"]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"to": "C5", "kind": "start"}));
    let m = refused_edit(edit_with(&server(), &["card", "edit", "C4"], Some(kept)));
    assert!(m.contains("to: null"), "{m}");
}

#[test]
fn force_in_the_editor_goes_with_a_merge() {
    let mut merging = projected();
    merging["fields"]["lifecycle"]["merged_into"] = json!("C3");
    let run = edit_with(
        &Server::card(),
        &["card", "edit", "C4", "--force"],
        Some(merging),
    );
    assert_eq!(
        sent(run),
        json!({
            "fields": {"lifecycle": {"merged_into": "C3"}},
            "ifVersion": {"lifecycle": 1},
            "force": true
        })
    );
    let mut retitled = projected();
    retitled["title"] = json!("Rewire it");
    let m = refused_edit(edit_with(
        &Server::card(),
        &["card", "edit", "C4", "--force"],
        Some(retitled),
    ));
    assert!(m.contains("--force goes with"), "{m}");
}

#[test]
fn bad_flags_are_refused_before_any_read() {
    for args in [
        &["--set=plan.order=abc"][..],
        &["--set=plan.order"],
        &["--unset=demo.model", "--unset=demo.model"],
    ] {
        let server = Server::card();
        local_error(flags(&server, args));
        assert!(server.asked.borrow().is_empty(), "{args:?} read the card");
    }
    let m = local_error(flags(
        &Server::card(),
        &["--unset=demo.model", "--unset=demo.model"],
    ));
    assert!(m.contains("given twice"), "{m}");
}

#[test]
fn an_answer_without_the_plan_is_not_cardplans() {
    let mut odd = primed();
    odd["plan"] = Value::Null;
    let server = Server::new(vec![(PRIME, odd)]);
    let m = local_error(flags(&server, &["--title=t"]));
    assert!(m.contains("not cardplan's answer"), "{m}");
}

#[test]
fn a_card_without_links_shows_an_empty_list() {
    let mut bare = primed();
    bare["card"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("links");
    let server = Server::new(vec![(PRIME, bare), (SCHEMAS, merged())]);
    let mut expected = projected();
    expected["fields"]["links"] = json!({"items": []});
    let run = edit_with(&server, &["card", "edit", "C4"], Some(expected.clone()));
    assert_eq!(run.shown, Some(expected));
    assert!(matches!(run.result, Ok(Edited::Unchanged(_))));
}

#[test]
fn a_link_item_of_the_wrong_shape_is_named() {
    for items in [
        json!(["C5"]),
        json!([{"kind": "start"}]),
        json!([{"to": "C5"}]),
    ] {
        let mut edited = projected();
        edited["fields"]["links"]["items"] = items;
        let m = refused_edit(in_editor(edited));
        assert!(m.contains("not {\"to\": CODE"), "{m}");
    }
}

#[test]
fn force_with_no_change_is_refused() {
    let run = edit_with(
        &Server::card(),
        &["card", "edit", "C4", "--force"],
        Some(projected()),
    );
    let Err(Failure::Local(m)) = run.result else {
        panic!("--force with no change is refused")
    };
    assert!(
        m.contains("--force goes with") && !m.contains("kept"),
        "{m}"
    );
    assert!(!run.file.unwrap().exists(), "an unchanged edit is kept");
}

#[test]
fn numbers_of_a_data_schema_go_back_as_the_server_wrote_them() {
    // The server's answer as text: the CLI must read the number exactly to send the
    // untouched field back unchanged with the data schema.
    let text = primed().to_string().replace(
        r#""model":"Opus 5.5""#,
        r#""model":"Opus 5.5","score":985.6906946328695"#,
    );
    let answer: Value = serde_json::from_str(&text).unwrap();
    let server = Server::new(vec![(PRIME, answer), (SCHEMAS, merged())]);
    let p = flags(&server, &["--set=demo.count=2"]).unwrap();
    let sent = String::from_utf8(p.write.body.clone()).unwrap();
    assert!(sent.contains("985.6906946328695"), "{sent}");
}

#[test]
fn no_editor_is_refused_before_any_read() {
    let server = Server::card();
    let cli = parse(&["card", "edit", "C4"]);
    let mut get = |path: &str| server.get(path);
    let mut unset = Fake {
        set: false,
        edit: |_: &Value| -> Result<Saved, Failure> { panic!("no editor to open") },
    };
    let result = prepare(&cli.command, Some("demo"), &mut get, &mut unset);
    assert!(matches!(result, Err(Failure::Local(m)) if m.contains("EDITOR")));
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn a_data_schema_shown_as_null_is_left_out() {
    let mut odd = primed();
    odd["card"]["fields"]["demo"] = Value::Null;
    let server = Server::new(vec![(PRIME, odd), (SCHEMAS, merged())]);
    let mut expected = projected();
    expected["fields"].as_object_mut().unwrap().remove("demo");
    let run = edit_with(&server, &["card", "edit", "C4"], Some(expected.clone()));
    assert_eq!(run.shown, Some(expected));
}

#[test]
fn unsetting_every_field_clears_the_data_schema() {
    let p = flags(
        &Server::card(),
        &[
            "--set=type.name=op",
            "--unset=demo.model",
            "--unset=demo.tags",
        ],
    )
    .unwrap();
    assert_eq!(
        body_of(&p)["fields"],
        json!({"type": {"name": "op"}, "demo": {}})
    );
}

#[test]
fn a_data_schema_takes_only_the_version_read_with_it() {
    let m = local_error(flags(
        &Server::card(),
        &["--set=demo.count=2", "--if-version=demo=4"],
    ));
    assert!(m.contains("at version 3"), "{m}");
    let p = flags(
        &Server::card(),
        &["--set=demo.count=2", "--if-version=demo=3"],
    )
    .unwrap();
    assert_eq!(body_of(&p)["ifVersion"], json!({"demo": 3}));
    // A built-in merges field by field, so any version may be given.
    let p = flags(
        &Server::card(),
        &["--set=plan.order=4", "--if-version=plan=9"],
    )
    .unwrap();
    assert_eq!(body_of(&p)["ifVersion"], json!({"plan": 9}));
}

#[test]
fn a_given_version_stands_in_for_one_that_cannot_be_read() {
    let mut prime = primed();
    prime["versions"]["plan"] = json!("two");
    let server = Server::new(vec![(PRIME, prime), (SCHEMAS, merged())]);
    let m = local_error(flags(&server, &["--set=plan.order=4"]));
    assert!(m.contains("pass --if-version plan=V"), "{m}");
    let p = flags(&server, &["--set=plan.order=4", "--if-version=plan=2"]).unwrap();
    assert_eq!(body_of(&p)["ifVersion"], json!({"plan": 2}));
}

#[test]
fn a_refusal_names_the_servers_schema_names_cleaned() {
    let mut prime = primed();
    prime["card"]["fields"]["x\x1b[2J\u{202E}"] = json!({"a": 1});
    prime["versions"]["x\x1b[2J\u{202E}"] = json!("two");
    let server = Server::new(vec![(PRIME, prime), (SCHEMAS, merged())]);
    let mut edited = projected();
    edited["fields"]["x\x1b[2J\u{202E}"] = json!({"a": 2});
    let m = refused_edit(edit_with(&server, &["card", "edit", "C4"], Some(edited)));
    assert!(m.contains("the card's x?[2J? version"), "{m}");
    assert!(m.contains("pass --if-version x?[2J?=V"), "{m}");
    let mut edited = projected();
    edited["fields"]["x\x1b[2J\u{202E}"] = json!("a");
    let m = refused_edit(edit_with(&server, &["card", "edit", "C4"], Some(edited)));
    assert!(m.contains("has x?[2J? that is not an object"), "{m}");
}

/// [`Server::card`], for a card that holds data of the plugin `sprint`.
fn planned() -> Server {
    let mut answer = primed();
    answer["card"]["fields"]["sprint"] =
        json!({"_v": 2, "key": "s1", "goal": "ship", "moved": "doing"});
    answer["versions"]["sprint"] = json!(2);
    let mut schemas = merged();
    let sprint = json!({"name": "sprint", "kind": "plugin", "definition": {
    "type": "object", "properties": {
        "key": {"type": "string"},
        "goal": {"type": "string", "nullable": true},
        "size": {"type": "integer", "nullable": true},
        "moved": {"type": "string", "nullable": true, "x-server-managed": true}
    }}});
    schemas["schemas"].as_array_mut().unwrap().push(sprint);
    Server::new(vec![(PRIME, answer), (SCHEMAS, schemas)])
}

#[test]
fn flags_send_only_the_named_fields_of_a_plugin() {
    let p = flags(
        &planned(),
        &["--set", "sprint.size=3", "--unset", "sprint.goal"],
    );
    assert_eq!(
        body_of(&p.unwrap()),
        json!({"fields": {"sprint": {"size": 3, "goal": null}}, "ifVersion": {"sprint": 2}})
    );
    // They merge, so another version may be given, as for a built-in.
    let p = flags(
        &planned(),
        &["--unset", "sprint.goal", "--if-version", "sprint=1"],
    );
    assert_eq!(body_of(&p.unwrap())["ifVersion"], json!({"sprint": 1}));
    for (args, why) in [
        (
            ["--unset", "sprint.key"],
            "sprint.key is required; unset every value the card holds of sprint to clear it",
        ),
        (
            ["--unset", "sprint.moved"],
            "sprint.moved is set by the server",
        ),
        (
            ["--set", "sprint.moved=x"],
            "sprint.moved is set by the server",
        ),
        (["--unset", "sprint.nope"], "sprint has no field nope"),
    ] {
        assert_eq!(local_error(flags(&planned(), &args)), why);
    }
}

#[test]
fn the_editor_shows_a_plugins_writable_fields_and_sends_the_changes() {
    let shown = edit_with(&planned(), &["card", "edit", "C4"], Some(json!({}))).shown;
    let shown = shown.unwrap();
    assert_eq!(
        shown["fields"]["sprint"],
        json!({"key": "s1", "goal": "ship", "size": null})
    );
    let edited = |change: &dyn Fn(&mut Map<String, Value>)| {
        let mut card = shown.clone();
        change(card["fields"].as_object_mut().unwrap());
        sent(edit_with(&planned(), &["card", "edit", "C4"], Some(card)))
    };
    let body = |sprint: Value| json!({"fields": {"sprint": sprint}, "ifVersion": {"sprint": 2}});
    // A changed field, one left out, and the whole group left out.
    let changed = edited(&|f| f["sprint"] = json!({"key": "s2", "size": null}));
    assert_eq!(changed, body(json!({"key": "s2", "goal": null})));
    let gone = edited(&|f| {
        f.remove("sprint");
    });
    assert_eq!(gone, body(Value::Null));
}

#[test]
fn a_plugin_the_card_holds_nothing_of_starts_at_version_zero() {
    let schemas = planned().answers.remove(1);
    let server = || Server::new(vec![(PRIME, primed()), schemas.clone()]);
    let expected = json!({"fields": {"sprint": {"key": "s1"}}, "ifVersion": {"sprint": 0}});
    let p = flags(&server(), &["--set", "sprint.key=s1"]);
    assert_eq!(body_of(&p.unwrap()), expected);
    let mut card = projected();
    card["fields"]["sprint"] = json!({"key": "s1"});
    let run = edit_with(&server(), &["card", "edit", "C4"], Some(card));
    assert_eq!(sent(run), expected);
}

#[test]
fn unsetting_all_a_plugin_holds_clears_it_whole() {
    let all = ["--unset", "sprint.key", "--unset", "sprint.goal"];
    let cleared = |args: &[&str]| body_of(&flags(&planned(), args).unwrap());
    let expected = json!({"fields": {"sprint": null}, "ifVersion": {"sprint": 2}});
    assert_eq!(cleared(&all), expected);
    // A field the card holds no value of may be named too.
    assert_eq!(
        cleared(&[&all[..], &["--unset", "sprint.size"]].concat()),
        expected
    );
    let moved = cleared(&[&all[..], &["--set", "type.name=op"]].concat());
    assert_eq!(moved["fields"]["sprint"], Value::Null);
    // Not while a value is set, nor with a field the server sets.
    let refused = |more: &[&str]| local_error(flags(&planned(), &[&all[..], more].concat()));
    assert_eq!(
        refused(&["--set", "sprint.size=3"]),
        "sprint.key is required; unset every value the card holds of sprint to clear it"
    );
    assert_eq!(
        refused(&["--unset", "sprint.moved"]),
        "sprint.moved is set by the server"
    );
}

#[test]
fn a_plugins_server_set_values_go_only_with_the_whole_group() {
    let holding = |sprint: Value| {
        let mut server = planned();
        server.answers[0].1["card"]["fields"]["sprint"] = sprint;
        server
    };
    let stamped = holding(json!({"_v": 2, "goal": "ship", "moved": "doing"}));
    let sprint = |server: &Server, args: &[&str]| {
        body_of(&flags(server, args).unwrap())["fields"]["sprint"].clone()
    };
    let unset = ["--unset", "sprint.goal"];
    let retype = ["--unset", "sprint.goal", "--set", "type.name=op"];
    assert_eq!(sprint(&stamped, &unset), json!({"goal": null}));
    assert_eq!(sprint(&stamped, &retype), Value::Null);
    // Naming the type the card has changes nothing.
    let same = ["--unset", "sprint.goal", "--set", "type.name=code"];
    assert_eq!(sprint(&stamped, &same), json!({"goal": null}));
    let only_stamps = holding(json!({"_v": 2, "moved": "doing"}));
    assert_eq!(sprint(&only_stamps, &retype), Value::Null);
    let refused = local_error(flags(&only_stamps, &["--unset", "sprint.key"]));
    assert!(refused.ends_with("holds no sprint.key"), "{refused}");
}

#[test]
fn a_plugin_cleared_whole_takes_only_the_version_read() {
    let all = ["--unset", "sprint.key", "--unset", "sprint.goal"];
    let given = |v: &str| flags(&planned(), &[&all[..], &["--if-version", v]].concat());
    assert_eq!(
        body_of(&given("sprint=2").unwrap())["ifVersion"],
        json!({"sprint": 2})
    );
    let refused = local_error(given("sprint=3"));
    assert!(refused.contains("sprint is at version 2"), "{refused}");
}

#[test]
fn a_card_read_without_a_type_can_be_given_one() {
    let mut server = planned();
    let fields = server.answers[0].1["card"]["fields"].as_object_mut();
    fields.unwrap().remove("type");
    let args = [
        "--unset",
        "sprint.key",
        "--unset",
        "sprint.goal",
        "--set",
        "type.name=op",
    ];
    let sent = body_of(&flags(&server, &args).unwrap());
    assert_eq!(
        sent["fields"],
        json!({"type": {"name": "op"}, "sprint": null})
    );
}
