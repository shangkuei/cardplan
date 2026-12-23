use super::*;
use crate::cli::Cli;
use crate::commands::tests::{parse, temp_file};
use crate::editor::Saved;
use std::cell::RefCell;

const PLAN: &str = "/api/v1/plans/demo/round1";

/// The plan read, as the server answers it.
fn read() -> Value {
    json!({
        "plan": {
            "project": "demo", "slug": "round1", "title": "Round 1", "workflows": {"default": "merge"},
            "status": "active", "version": 4, "created_at": "2026-12-12T00:00:00.000Z",
            "updated_at": "2026-12-12T00:00:00.000Z", "kicker": "Build", "lede": "Why.\n",
            "revision": null, "lane_label": "Lane", "preamble": null, "op_preamble": null
        },
        "lanes": [
            {"key": "core", "title": "Core", "note": "the base"},
            {"key": "edge", "title": "Edge", "note": null}
        ],
        "phases": [{"key": "p1", "title": "One", "note": null}],
        "links": [{"label": "Repo", "url": "https://example.com/r"}],
        "milestones": [{"code": "M1", "title": "First", "body": null, "lane": "core",
                        "deps": ["C1", {"hidden": true}, null]}],
        "decisions": [{"title": "Use SQLite", "body": "b", "decided_at": "2026-12-12",
                       "ref": null, "card": "D1", "reopened": true}],
        "stats": {"open": 1, "ready": 1, "to_decide": 0, "wait": 0, "doing": 0, "later": 0,
                  "closed": 0, "done": 0, "merged": 0, "unknown": 0},
        "cards": [{"id": 1, "code": "C1", "title": "Base", "versions": {},
                   "fields": {"workflow": {"state": "open"}, "plan": {"lane": "core"}},
                   "readiness": "ready", "waits_on": []}]
    })
}

/// Answers the plan read and records each read.
struct Server {
    answer: Value,
    asked: RefCell<Vec<String>>,
}

impl Server {
    fn new() -> Server {
        Server {
            answer: read(),
            asked: RefCell::new(Vec::new()),
        }
    }

    fn get(&self, path: &str) -> Result<Value, Failure> {
        self.asked.borrow_mut().push(path.to_owned());
        if path == PLAN {
            Ok(self.answer.clone())
        } else {
            Err(Failure::Local(format!("no answer for {path}")))
        }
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

/// What a run saw: the result, what the editor showed, and its file.
struct Run {
    result: Result<Edited, Failure>,
    shown: Option<Value>,
    file: Option<std::path::PathBuf>,
}

fn run(server: &Server, args: &[&str], edited: Option<Value>, editor_set: bool) -> Run {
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
        &mut Fake {
            set: editor_set,
            edit,
        },
    )
    .map(|e| e.expect("plan edit"));
    Run {
        result,
        shown: shown.into_inner(),
        file: file.into_inner(),
    }
}

fn flags(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let mut all = vec!["plan", "edit", "round1"];
    all.extend_from_slice(args);
    match run(server, &all, None, true).result? {
        Edited::Write(p) => Ok(p),
        Edited::Unchanged(_) => panic!("flags always write"),
    }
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

#[test]
fn flags_patch_the_named_settings_against_the_plan_version() {
    let server = Server::new();
    let preamble = temp_file(b"Read the plan first.\n");
    let p = flags(
        &server,
        &[
            "--title=Round one",
            "--workflow=deferrable",
            "--move=review=doing",
            &format!("--preamble-file={}", preamble.display()),
            "--unset=kicker",
            "--unset=links",
        ],
    )
    .unwrap();
    std::fs::remove_file(&preamble).unwrap();
    assert_eq!(p.write.method, Method::Patch);
    assert_eq!(p.write.path, PLAN);
    assert!(p.write.content);
    assert_eq!(p.write.rerun, ["plan", "edit", "demo/round1"]);
    assert_eq!(
        body_of(&p),
        json!({
            "title": "Round one",
            "workflows": {"default": "deferrable"},
            "state_map": {"review": "doing"},
            "preamble": "Read the plan first.\n",
            "kicker": null,
            "links": [],
            "ifVersion": {"plan": 4}
        })
    );
    assert_eq!(*server.asked.borrow(), vec![PLAN]);
}

#[test]
fn a_given_version_skips_the_read_unless_lanes_need_their_notes() {
    let server = Server::new();
    let p = flags(
        &server,
        &[
            "--lede=New",
            "--link=Docs=https://x.test/d",
            "--if-version=9",
        ],
    )
    .unwrap();
    assert_eq!(
        body_of(&p),
        json!({"lede": "New", "links": [{"label": "Docs", "url": "https://x.test/d"}],
               "ifVersion": {"plan": 9}})
    );
    assert!(server.asked.borrow().is_empty());
    // Lanes keep the notes the plan has, by key, in the order given.
    let p = flags(
        &server,
        &[
            "--lane=edge=Edge 2",
            "--lane=core=Core",
            "--lane=new=New",
            "--phase=p2=Two",
            "--if-version=4",
        ],
    )
    .unwrap();
    assert_eq!(
        body_of(&p),
        json!({
            "lanes": [
                {"key": "edge", "title": "Edge 2", "note": null},
                {"key": "core", "title": "Core", "note": "the base"},
                {"key": "new", "title": "New", "note": null}
            ],
            "phases": [{"key": "p2", "title": "Two", "note": null}],
            "ifVersion": {"plan": 4}
        })
    );
    assert_eq!(*server.asked.borrow(), vec![PLAN]);
    // Notes read at one version are not sent with another.
    let m = local_error(flags(&server, &["--lane=core=Core", "--if-version=9"]));
    assert!(m.contains("the plan is at version 4, not 9"), "{m}");
}

#[test]
fn a_read_without_lanes_is_not_cardplans() {
    let mut server = Server::new();
    server.answer.as_object_mut().unwrap().remove("lanes");
    let m = local_error(flags(&server, &["--lane=core=Core"]));
    assert!(m.contains("not cardplan's answer"), "{m}");
}

#[test]
fn bad_flags_are_refused_before_any_read() {
    let server = Server::new();
    for (args, message) in [
        (&["--unset=title"][..], "--unset title"),
        (&["--unset=lede", "--unset=lede"], "given twice"),
        (&["--lede=x", "--unset=lede"], "both set and unset"),
        (&["--unset=lanes", "--lane=a=A"], "both set and unset"),
        (&["--unset=phases", "--phase=a=A"], "both set and unset"),
        (
            &["--unset=links", "--link=a=https://x.test/"],
            "both set and unset",
        ),
        (
            &["--unset=preamble", "--preamble-file=/nonexistent/p"],
            "both set and unset",
        ),
        (&["--link=Docs"], "is not LABEL=URL"),
        (
            &["--lane=a=A", "--lane=a=B", "--if-version=1"],
            "given twice",
        ),
        (&["--lane==A", "--if-version=1"], "is not KEY=TITLE"),
        (&["--title=T", "--write-id=bad id"], "write id"),
    ] {
        let m = local_error(flags(&server, args));
        assert!(m.contains(message), "{args:?}: {m}");
    }
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn the_editor_sends_only_what_changed() {
    let server = Server::new();
    let mut edited = projection(&read()).unwrap();
    edited["title"] = json!("Round one");
    edited["lanes"][0]["note"] = json!(null);
    edited["revision"] = json!("r2");
    let ran = run(&server, &["plan", "edit", "round1"], Some(edited), true);
    // The editor shows every setting a PATCH writes, and nothing else.
    let shown = ran.shown.unwrap();
    assert_eq!(shown.as_object().unwrap().keys().collect::<Vec<_>>(), {
        let mut keys = SETTINGS.to_vec();
        keys.sort_unstable();
        keys
    });
    assert_eq!(shown["lanes"], read()["lanes"]);
    let Ok(Edited::Write(p)) = ran.result else {
        panic!("expected a write");
    };
    assert_eq!(
        body_of(&p),
        json!({
            "title": "Round one",
            "revision": "r2",
            "lanes": [
                {"key": "core", "title": "Core", "note": null},
                {"key": "edge", "title": "Edge", "note": null}
            ],
            "ifVersion": {"plan": 4}
        })
    );
    assert_eq!(p.edit_file, ran.file);
    std::fs::remove_file(ran.file.unwrap()).unwrap();
}

#[test]
fn an_unchanged_edit_sends_nothing() {
    let server = Server::new();
    // A setting taken out of the file stays as it is.
    let mut edited = projection(&read()).unwrap();
    edited.as_object_mut().unwrap().remove("lede");
    let ran = run(&server, &["plan", "edit", "round1"], Some(edited), true);
    assert!(matches!(ran.result, Ok(Edited::Unchanged(ref p)) if p == "plan demo/round1"));
    assert!(!ran.file.unwrap().exists());
}

#[test]
fn a_bad_edit_keeps_the_file() {
    let server = Server::new();
    for edited in [json!(["no"]), json!({"title": "T", "status": "archived"})] {
        let ran = run(&server, &["plan", "edit", "round1"], Some(edited), true);
        let m = local_error(ran.result);
        let file = ran.file.unwrap();
        assert!(m.contains(&file.display().to_string()), "{m}");
        std::fs::remove_file(file).unwrap();
    }
}

#[test]
fn the_editor_takes_no_version_and_needs_editor() {
    let server = Server::new();
    let m = local_error(
        run(
            &server,
            &["plan", "edit", "round1", "--if-version=3"],
            None,
            true,
        )
        .result,
    );
    assert!(m.contains("--if-version goes with setting flags"), "{m}");
    let m = local_error(run(&server, &["plan", "edit", "round1"], None, false).result);
    assert!(m.contains("--lane"), "{m}");
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn from_file_sends_the_saved_request() {
    let server = Server::new();
    let file = temp_file(br#"{"title":"T","ifVersion":{"plan":4}}"#);
    let ran = run(
        &server,
        &[
            "plan",
            "edit",
            "demo/round1",
            &format!("--from-file={}", file.display()),
            "--write-id=w1",
        ],
        None,
        true,
    );
    let Ok(Edited::Write(p)) = ran.result else {
        panic!("expected a write");
    };
    assert_eq!(p.write.body, br#"{"title":"T","ifVersion":{"plan":4}}"#);
    assert_eq!(p.from_file.as_deref(), Some(file.as_path()));
    assert!(server.asked.borrow().is_empty());
    std::fs::remove_file(file).unwrap();
    for flag in [
        "--title=T",
        "--if-version=1",
        "--lane=a=A",
        "--unset=kicker",
    ] {
        let parsed = Cli::parse_args([
            "cardplan",
            "plan",
            "edit",
            "round1",
            "--from-file=f",
            "--write-id=w",
            flag,
        ]);
        assert!(parsed.is_err(), "{flag}");
    }
    assert!(
        Cli::parse_args(["cardplan", "plan", "edit", "round1", "--from-file=f"]).is_err(),
        "--from-file needs --write-id"
    );
}

#[test]
fn show_prints_the_plan_for_people() {
    let mut server = Server::new();
    server.answer["plan"]["preamble"] = json!("one\ntwo\n");
    server.answer["decisions"].as_array_mut().unwrap().push(
        json!({"title": "Kept", "body": null, "decided_at": "2026-12-11",
                     "ref": null, "card": null, "reopened": false}),
    );
    server.answer["decisions"].as_array_mut().unwrap().push(
        json!({"title": "Moved", "body": null, "decided_at": "2026-12-10",
               "ref": null, "card": {"hidden": true}, "reopened": false}),
    );
    let cli = parse(&["plan", "show", "round1"]);
    let mut get = |path: &str| server.get(path);
    let view = view(&cli.command, Some("demo"), &mut get).unwrap().unwrap();
    assert_eq!(view.json, server.answer);
    let text = view.text;
    for part in [
        "demo/round1  Round 1\n",
        "kicker: Build\n",
        "workflow: merge  status: active  version: 4\n",
        "\nWhy.\n",
        "preamble: 2 lines (--json shows it)\n",
        "  Repo  https://example.com/r\n",
        "lanes (Lane):",
        "the base",
        "C1, (a card you cannot read), (no card of the project)",
        "Use SQLite (reopened)  2026-12-12  D1\n",
        "Kept  2026-12-11  -\n",
        "Moved  2026-12-10  (a card you cannot read)\n",
        "cards: 1\nopen 1 (ready 1, to decide 0, waiting 0)  doing 0  later 0  closed 0 (done 0, merged 0)\n",
        "ready",
    ] {
        assert!(text.contains(part), "missing {part:?} in\n{text}");
    }
    assert!(!text.contains("revision:"), "{text}");
    assert!(!text.contains("could not place"), "{text}");
}

#[test]
fn show_cleans_the_lede_line_by_line() {
    let mut server = Server::new();
    server.answer["plan"]["lede"] = json!("a\u{1b}[2J\nb\u{202e}c\n\t- d\n");
    server.answer["plan"]["lane_label"] = json!("");
    let cli = parse(&["plan", "show", "round1"]);
    let mut get = |path: &str| server.get(path);
    let text = view(&cli.command, Some("demo"), &mut get)
        .unwrap()
        .unwrap()
        .text;
    assert!(text.contains("\na?[2J\nb?c\n    - d\n"), "{text}");
    assert!(text.contains("\nlanes:\n"), "{text}");
}

#[test]
fn a_version_that_is_not_whole_says_what_to_do() {
    let mut server = Server::new();
    server.answer["plan"]["version"] = json!("4");
    let m = local_error(flags(&server, &["--title=T"]));
    assert!(m.ends_with("pass --if-version"), "{m}");
    let m = local_error(flags(&server, &["--lane=a=A", "--if-version=4"]));
    assert!(m.contains("--lane and --phase need it"), "{m}");
    let edited = projection(&read()).unwrap();
    let m = local_error(run(&server, &["plan", "edit", "round1"], Some(edited), true).result);
    assert!(m.contains("name the change with flags"), "{m}");
}

#[test]
fn show_says_how_many_cards_it_could_not_place() {
    let mut server = Server::new();
    server.answer["stats"]["unknown"] = json!(2);
    let cli = parse(&["plan", "show", "round1"]);
    let mut get = |path: &str| server.get(path);
    let text = view(&cli.command, Some("demo"), &mut get)
        .unwrap()
        .unwrap()
        .text;
    assert!(
        text.contains("2 cards the server could not place"),
        "{text}"
    );
}

#[test]
fn workflow_flags_name_the_default_and_single_types() {
    let args = |given: &[&str]| given.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        workflows(&args(&["code=merge-pr", "merge", "op=deferrable"])).unwrap(),
        json!({"default": "merge", "code": "merge-pr", "op": "deferrable"})
    );
    for (given, says) in [
        (&["code=merge-pr"][..], "without TYPE"),
        (&["merge", "deferrable"], "default is given twice"),
        (
            &["merge", "code=merge", "code=merge-pr"],
            "code is given twice",
        ),
        (&["merge", "code="], "TYPE=NAME"),
        (&["merge", "=merge"], "TYPE=NAME"),
    ] {
        let message = local_error(workflows(&args(given)));
        assert!(message.contains(says), "{given:?}: {message}");
    }
}

#[test]
fn a_plan_shows_the_workflows_of_single_types_after_its_default() {
    let mut shown = read();
    let plan = PlanRef {
        project: "demo".into(),
        plan: "round1".into(),
    };
    assert!(show(&plan, &shown).contains("workflow: merge  status"));
    shown["plan"]["workflows"] =
        json!({"default": "merge", "code": "merge-pr", "op": "deferrable"});
    let text = show(&plan, &shown);
    assert!(
        text.contains("workflow: merge (code: merge-pr, op: deferrable)  status"),
        "{text}"
    );
}
