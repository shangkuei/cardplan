use super::*;
use crate::commands::tests::parse;
use std::cell::RefCell;

/// Answers the listing of a built-in workflow and the project's `small`, and records
/// each read.
#[derive(Default)]
struct Server {
    asked: RefCell<Vec<String>>,
}

impl Server {
    fn get(&self, path: &str) -> Value {
        self.asked.borrow_mut().push(path.to_owned());
        json!({"workflows": [
            {"name": "merge", "builtin": true, "version": 1, "initial": "open",
             "states": [{"key": "open", "label": "未開始", "class": "open", "rules": []}],
             "transitions": []},
            small()
        ]})
    }
}

/// The project's workflow, as the server lists it.
fn small() -> Value {
    json!({"name": "small", "builtin": false, "version": 4, "initial": "new",
    "states": [
        {"key": "new", "label": "待辦", "class": "open", "rules": []},
        {"key": "done", "label": "完成", "class": "done",
         "rules": [{"rule": "record_decision"},
                   {"rule": "require_field", "field": "extra.model", "this_write": true}]}
    ],
    "transitions": [
        {"from": "*", "to": "done", "by": ["session", "owner"], "rules": []}
    ]})
}

/// A file that is removed when dropped.
struct File(std::path::PathBuf);

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn temp_file(text: &str) -> File {
    File(crate::commands::tests::temp_file(text.as_bytes()))
}

impl File {
    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

fn prepared(server: &Server, args: &[&str]) -> Result<Prepared, Failure> {
    let mut get = |path: &str| Ok(server.get(path));
    prepare(&parse(args).command, Some("demo"), &mut get).map(|p| p.expect("a workflow write"))
}

fn refused(args: &[&str]) -> String {
    match prepared(&Server::default(), args) {
        Err(Failure::Local(message)) => message,
        Err(other) => panic!("not refused here: {other:?}"),
        Ok(_) => panic!("not refused: {args:?}"),
    }
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

/// `small` without the keys that are not its content.
fn content() -> Value {
    let mut content = small();
    for key in ["name", "builtin", "version"] {
        content.as_object_mut().unwrap().remove(key);
    }
    content
}

#[test]
fn add_copies_a_workflow_or_sends_a_files_content() {
    let server = Server::default();
    let p = prepared(&server, &["workflow", "add", "mine", "--copy-of=merge"]).unwrap();
    assert_eq!(p.write.method, Method::Post);
    assert_eq!(p.write.path, "/api/v1/workflows/demo");
    assert_eq!(body_of(&p), json!({"name": "mine", "copy_of": "merge"}));
    assert_eq!(p.write.rerun, ["workflow", "add", "mine", "--project=demo"]);

    // The name given wins over the file's.
    let file = temp_file(&small().to_string());
    let args = [
        "workflow",
        "add",
        "mine",
        "--project=other",
        "-f",
        file.path(),
    ];
    let p = prepared(&server, &args).unwrap();
    assert_eq!(p.write.path, "/api/v1/workflows/other");
    let mut sent = content();
    sent["name"] = json!("mine");
    assert_eq!(body_of(&p), sent);
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn edit_sends_the_files_parts_at_the_version_it_was_shown_at() {
    let server = Server::default();
    let file = temp_file(&small().to_string());
    let edit = ["workflow", "edit", "small", "-f", file.path()];
    let p = prepared(&server, &[&edit[..], &["--move=doing=new"]].concat()).unwrap();
    assert_eq!(p.write.method, Method::Patch);
    assert_eq!(p.write.path, "/api/v1/workflows/demo/small");
    let mut sent = content();
    sent["state_map"] = json!({"doing": "new"});
    sent["ifVersion"] = json!({"workflow": 4});
    assert_eq!(body_of(&p), sent);
    // The flag wins, over a version it cannot read too.
    let bad = temp_file(r#"{"version": "4", "initial": "new"}"#);
    for file in [&file, &bad] {
        let args = [
            "workflow",
            "edit",
            "small",
            "-f",
            file.path(),
            "--if-version=9",
        ];
        let p = prepared(&server, &args).unwrap();
        assert_eq!(body_of(&p)["ifVersion"], json!({"workflow": 9}));
    }
    // A file cut down to its parts still holds its version.
    let part = temp_file(r#"{"version": 3, "initial": "new"}"#);
    let p = prepared(&server, &["workflow", "edit", "small", "-f", part.path()]).unwrap();
    assert_eq!(body_of(&p)["ifVersion"], json!({"workflow": 3}));
    assert!(server.asked.borrow().is_empty());
}

#[test]
fn edit_reads_the_version_a_file_does_not_have() {
    let part = temp_file(r#"{"initial": "todo"}"#);
    // Another workflow's version says nothing about this one.
    let mut other = small();
    other["name"] = json!("other");
    other["version"] = json!(99);
    let other = temp_file(&other.to_string());
    for file in [&part, &other] {
        let server = Server::default();
        let args = ["workflow", "edit", "small", "-f", file.path()];
        let p = prepared(&server, &args).unwrap();
        assert_eq!(body_of(&p)["ifVersion"], json!({"workflow": 4}));
        assert_eq!(*server.asked.borrow(), ["/api/v1/workflows/demo"]);
    }
}

#[test]
fn bad_files_and_moves_are_refused_before_a_write() {
    let misspelt = temp_file(r#"{"state": []}"#);
    let list = temp_file("[]");
    let text = temp_file("initial: todo");
    let version = temp_file(r#"{"version": "4", "initial": "new"}"#);
    let part = temp_file(r#"{"initial": "todo"}"#);
    let edit = |name: &'static str, file: &File, more: &[&str]| {
        let args = ["workflow", "edit", name, "-f", file.path()];
        refused(&[&args[..], more].concat())
    };
    assert!(edit("small", &misspelt, &[]).contains("`state`"));
    assert!(edit("small", &version, &[]).contains("not a whole number"));
    assert!(edit("small", &list, &[]).contains("a JSON object"));
    assert!(edit("small", &text, &[]).contains("is not JSON"));
    assert!(edit("nowhere", &part, &[]).contains("no workflow nowhere"));
    assert!(edit("small", &part, &["--move=a"]).contains("FROM=TO"));
    assert!(edit("small", &part, &["--move=a=b", "--move=a=c"]).contains("given twice"));
}

#[test]
fn a_refusal_prints_the_files_text_cleaned() {
    // As `workflow show --json` saved from a hostile server parses: the escapes decoded.
    let key = temp_file(r#"{"st\u001b[2J\u202eate": []}"#);
    let version = temp_file(r#"{"version": "4\u009b\u202e", "initial": "new"}"#);
    let said = |command: &[&str], file: &File| refused(&[command, &["-f", file.path()]].concat());
    for command in [["workflow", "add", "small"], ["workflow", "edit", "small"]] {
        let m = said(&command, &key);
        assert!(m.contains("`st?[2J?ate`"), "{m:?}");
    }
    let m = said(&["workflow", "edit", "small"], &version);
    assert!(m.contains(r#"version is "4??", not"#), "{m:?}");
}

fn viewed(args: &[&str]) -> View {
    let server = Server::default();
    let mut get = |path: &str| Ok(server.get(path));
    let view = view(&parse(args).command, Some("demo"), &mut get).unwrap();
    view.expect("a workflow read")
}

#[test]
fn ls_and_show_print_states_moves_and_rules() {
    let text = viewed(&["workflow", "ls"]).text;
    let small_line = text.lines().find(|l| l.starts_with("small")).unwrap();
    assert!(small_line.contains("project") && small_line.contains("new, done"));
    assert!(text.contains("built-in"), "{text}");

    let shown = viewed(&["workflow", "show", "small"]);
    assert_eq!(shown.json, small());
    for part in [
        "small  project  version: 4  new cards start in: new",
        "record_decision; require_field field=extra.model this_write=true",
        "session, owner",
    ] {
        assert!(shown.text.contains(part), "{part}: {}", shown.text);
    }
}

#[test]
fn the_initial_state_of_a_listed_workflow_is_known() {
    let listed = Server::default().get("");
    // A built-in one is known without the listing.
    assert_eq!(initial(None, "merge").as_deref(), Some("todo"));
    assert_eq!(initial(Some(&listed), "small").as_deref(), Some("new"));
    assert_eq!(initial(Some(&listed), "gone"), None);
}
