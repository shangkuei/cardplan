use super::*;
use serde_json::json;

pub(super) fn parse(args: &[&str]) -> Cli {
    let mut all = vec!["cardplan"];
    all.extend_from_slice(args);
    Cli::parse_args(all).unwrap()
}

fn prepared(args: &[&str], default: Option<&str>) -> Prepared {
    let mut no_reads = |path: &str| -> Result<Value, Failure> { panic!("unexpected read {path}") };
    prepare(&parse(args).command, default, &mut no_reads).unwrap()
}

/// Prepares `args`, then the rerun line it would print (with the default project changed
/// in between), and checks both send the same request.
fn assert_rerun_sends_the_same_bytes(args: &[&str], default: Option<&str>) {
    let first = prepared(args, default);
    let mut rerun: Vec<String> = first.write.rerun.clone();
    rerun.extend([
        "--server".into(),
        "https://plan.example".into(),
        "--write-id".into(),
        "id-1".into(),
    ]);
    let words: Vec<&str> = rerun.iter().map(String::as_str).collect();
    let again = prepared(&words, Some("moved-elsewhere"));
    assert_eq!(again.write, first.write);
    assert_eq!(again.write_id, "id-1");
}

fn body_of(p: &Prepared) -> Value {
    serde_json::from_slice(&p.write.body).unwrap()
}

#[test]
fn project_add_reruns_from_its_flags() {
    let args = [
        "project",
        "add",
        "demo",
        "--repo",
        "o/r",
        "--name",
        "示範 計畫",
    ];
    let p = prepared(&args, None);
    assert_eq!(p.write.path, "/api/v1/projects");
    assert_eq!(
        body_of(&p),
        json!({"slug": "demo", "repo": "o/r", "name": "示範 計畫"})
    );
    assert_rerun_sends_the_same_bytes(&args, None);
    assert_rerun_sends_the_same_bytes(&["project", "add", "demo"], None);
}

#[test]
fn plan_add_pins_the_project_it_resolved() {
    let args = [
        "plan",
        "add",
        "round4",
        "--title",
        "第四輪",
        "--workflow",
        "merge",
    ];
    let p = prepared(&args, Some("demo"));
    assert_eq!(p.write.rerun[2], "demo/round4");
    assert_eq!(
        body_of(&p),
        json!({"project": "demo", "slug": "round4", "title": "第四輪", "workflow": "merge"})
    );
    assert_rerun_sends_the_same_bytes(&args, Some("demo"));
}

#[test]
fn the_same_flags_serialize_to_the_same_bytes() {
    let args = ["project", "add", "demo", "--name", "n", "--repo", "o/r"];
    assert_eq!(
        prepared(&args, None).write.body,
        prepared(&args, None).write.body
    );
}

#[test]
fn a_value_starting_with_a_dash_survives_the_rerun_line() {
    assert_rerun_sends_the_same_bytes(
        &["project", "add", "demo", "--name=-beta", "--repo=o/r"],
        None,
    );
    assert_rerun_sends_the_same_bytes(
        &["plan", "add", "demo/r", "--title=-x", "--workflow=merge"],
        None,
    );
}

/// An API that answers the project listing with `listing`.
struct Listing {
    server: crate::settings::Server,
    listing: &'static [u8],
}

impl Api for Listing {
    fn send(
        &self,
        method: Method,
        path: &str,
        _: Option<&[u8]>,
        _: Option<&str>,
    ) -> crate::client::Answer {
        assert_eq!((method, path), (Method::Get, "/api/v1/projects"));
        crate::client::Answer::Definite {
            status: 200,
            body: self.listing.to_vec(),
        }
    }

    fn server(&self) -> &crate::settings::Server {
        &self.server
    }
}

fn login_env() -> (Env, Settings) {
    let dir = std::env::temp_dir().join(format!("cardplan-login-{}", uuid::Uuid::now_v7()));
    let env = Env {
        vars: Default::default(),
        config_dir: Some(dir),
    };
    let settings = Settings::for_login(&env, Some("https://plan.example")).unwrap();
    (env, settings)
}

#[test]
fn login_saves_the_token_only_once_the_server_answers_like_cardplan() {
    let (env, settings) = login_env();
    let html = Listing {
        server: settings.server.clone(),
        listing: b"<html>welcome</html>",
    };
    let err = check_and_save(&env, &settings, "tok".into(), &html).unwrap_err();
    assert!(matches!(err, Failure::Local(m) if m.contains("cardplan server")));
    assert_eq!(env.credentials().unwrap(), None, "nothing saved");
    let api = Listing {
        server: settings.server.clone(),
        listing: br#"{"projects":[]}"#,
    };
    check_and_save(&env, &settings, "tok".into(), &api).unwrap();
    let saved = env.credentials().unwrap().unwrap();
    assert_eq!(
        (saved.server.as_str(), saved.token.as_str()),
        ("https://plan.example", "tok")
    );
}

#[test]
fn login_refuses_plain_http_off_loopback_before_asking_for_a_token() {
    let env = Env::default();
    let remote = Settings::for_login(&env, Some("http://plan.example")).unwrap();
    assert!(token_allowed(&remote).is_err());
    let local = Settings::for_login(&env, Some("http://127.0.0.1:8080")).unwrap();
    assert!(token_allowed(&local).is_ok());
}

/// Splits a POSIX shell line printed by the CLI: plain words, '…' quoting and \' escapes.
pub(super) fn shell_words(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\'' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if !quoted => escaped = true,
            ' ' if !quoted => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
}

#[test]
fn the_printed_rerun_line_parses_back_into_the_same_write() {
    let args = [
        "plan",
        "add",
        "round4",
        "--title",
        "it's 第 4 輪 $x",
        "--workflow",
        "merge",
    ];
    // A write id may start with `-`.
    let first = prepared(&args, Some("demo"));
    let line = crate::write::rerun_line("https://plan.example", &first.write, "-id-9", None);
    let words = shell_words(&line);
    assert_eq!(words[0], "cardplan");
    let words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let again = prepared(&words, None);
    assert_eq!(again.write, first.write);
    assert_eq!(again.write_id, "-id-9");
}

#[test]
fn a_bad_write_id_is_refused_while_preparing() {
    let cli = parse(&["project", "add", "demo", "--write-id=a b"]);
    let mut no_reads = |_: &str| -> Result<Value, Failure> { unreachable!() };
    let err = prepare(&cli.command, None, &mut no_reads).unwrap_err();
    assert!(matches!(err, Failure::Local(m) if m.contains("not a write id")));
}

pub(super) fn temp_file(bytes: &[u8]) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("cardplan-cmd-{}.json", uuid::Uuid::now_v7()));
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn schema_put_reads_the_layer_version_it_leaves_out() {
    let def = temp_file(br#"{"type":"object","properties":{"level":{"type":"string"}}}"#);
    let file = def.to_str().unwrap();
    let asked = std::cell::RefCell::new(Vec::new());
    let mut get = |path: &str| -> Result<Value, Failure> {
        asked.borrow_mut().push(path.to_owned());
        Ok(json!({"schemas": [{"name": "risk", "version": 3}, {"name": "type", "version": 1}]}))
    };
    let cli = parse(&["schema", "put", "risk", "--plan", "round4", "-f", file]);
    let p = prepare(&cli.command, Some("demo"), &mut get).unwrap();
    assert_eq!(*asked.borrow(), ["/api/v1/schemas/demo/plans/round4?raw=1"]);
    assert_eq!(p.write.method, Method::Put);
    assert_eq!(p.write.path, "/api/v1/schemas/demo/plans/round4/risk");
    assert!(p.write.content);
    assert_eq!(body_of(&p)["ifVersion"], 3);
    assert_eq!(
        body_of(&p)["definition"]["properties"]["level"]["type"],
        "string"
    );
    assert_eq!(
        p.write.rerun,
        ["schema", "put", "risk", "--plan=demo/round4"]
    );

    // A layer the listing does not have yet is new: version 0.
    let cli = parse(&["schema", "put", "cost", "-f", file]);
    let p = prepare(&cli.command, Some("demo"), &mut get).unwrap();
    assert_eq!(p.write.path, "/api/v1/schemas/demo/cost");
    assert_eq!(body_of(&p)["ifVersion"], 0);

    // A layer that is listed without a whole-number version is not new.
    let mut odd = |_: &str| -> Result<Value, Failure> {
        Ok(json!({"schemas": [{"name": "risk", "version": "3"}]}))
    };
    let cli = parse(&["schema", "put", "risk", "-f", file]);
    let Err(Failure::Local(message)) = prepare(&cli.command, Some("demo"), &mut odd) else {
        panic!("a listed layer without a version must not be written as new");
    };
    assert!(message.contains("--if-version"), "{message}");
    std::fs::remove_file(def).unwrap();
}

#[test]
fn a_schema_put_rerun_sends_the_body_file_as_it_is() {
    let def = temp_file(br#"{"type":"object"}"#);
    let first = prepared(
        &[
            "schema",
            "put",
            "risk",
            "-f",
            def.to_str().unwrap(),
            "--if-version=2",
        ],
        Some("demo"),
    );
    // What `write::send` saves before sending, and the line it prints.
    let saved = temp_file(&first.write.body);
    let line = crate::write::rerun_line("https://plan.example", &first.write, "id-3", Some(&saved));
    let words = shell_words(&line);
    let words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    // The definition file may change since; the rerun never reads it.
    std::fs::write(&def, b"{}").unwrap();
    let again = prepared(&words, Some("moved-elsewhere"));
    assert_eq!(again.write, first.write);
    assert_eq!(again.from_file.as_deref(), Some(saved.as_path()));
    assert_eq!(again.write_id, "id-3");
    for f in [def, saved] {
        std::fs::remove_file(f).unwrap();
    }
}

#[test]
fn schema_put_refuses_a_bad_name_or_a_file_that_is_not_json() {
    let def = temp_file(b"not json");
    let file = def.to_str().unwrap();
    let mut get = |_: &str| -> Result<Value, Failure> { Ok(json!({"schemas": []})) };
    for (args, said) in [
        (
            vec!["schema", "put", "Risk", "-f", file],
            "not a schema name",
        ),
        (vec!["schema", "put", "risk", "-f", file], "is not JSON"),
    ] {
        let err = prepare(&parse(&args).command, Some("demo"), &mut get).unwrap_err();
        assert!(
            matches!(&err, Failure::Local(m) if m.contains(said)),
            "{err:?}"
        );
    }
    std::fs::remove_file(def).unwrap();
}

#[test]
fn listings_resolve_the_default_project() {
    let at = |args: &[&str]| {
        read(&parse(args).command, Some("demo"))
            .unwrap()
            .unwrap()
            .path
    };
    assert_eq!(at(&["plan", "ls"]), "/api/v1/plans?project=demo");
    assert_eq!(
        at(&["plan", "ls", "--project", "other"]),
        "/api/v1/plans?project=other"
    );
    assert_eq!(at(&["schema", "ls"]), "/api/v1/schemas/demo");
    assert_eq!(
        at(&["schema", "ls", "--plan", "round4", "--raw"]),
        "/api/v1/schemas/demo/plans/round4?raw=1"
    );
    assert!(read(&parse(&["plan", "ls"]).command, None).is_err());
    assert!(
        read(&parse(&["project", "add", "demo"]).command, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_listing_prints_its_columns() {
    let r = read(&parse(&["schema", "ls", "--raw"]).command, Some("demo"))
        .unwrap()
        .unwrap();
    let listed = json!({"schemas": [{"name": "risk", "kind": "data", "version": 2}]});
    assert_eq!(r.table(&listed), "NAME  KIND  VERSION\nrisk  data  2\n");
}

#[test]
fn plan_ls_prints_each_plans_counts() {
    let r = read(&parse(&["plan", "ls"]).command, Some("demo"))
        .unwrap()
        .unwrap();
    let listed = json!({"plans": [{"slug": "r1", "title": "Round", "workflow": "merge",
        "status": "active", "stats": {"open": 7, "ready": 4, "to_decide": 1, "wait": 2,
        "doing": 1, "later": 0, "closed": 2, "done": 1, "merged": 1, "unknown": 0}}]});
    let table = r.table(&listed);
    let lines: Vec<Vec<&str>> = table
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        lines,
        [
            vec![
                "PLAN", "TITLE", "WORKFLOW", "STATUS", "OPEN", "READY", "DECIDE", "WAIT", "DOING",
                "LATER", "DONE", "MERGED", "UNKNOWN"
            ],
            vec![
                "r1", "Round", "merge", "active", "7", "4", "1", "2", "1", "0", "1", "1", "0"
            ],
        ]
    );
}

#[test]
fn schema_put_checks_the_write_id_before_reading_the_version() {
    let def = temp_file(b"{}");
    let cli = parse(&[
        "schema",
        "put",
        "risk",
        "-f",
        def.to_str().unwrap(),
        "--write-id=a b",
    ]);
    let mut no_reads = |path: &str| -> Result<Value, Failure> { panic!("unexpected read {path}") };
    let err = prepare(&cli.command, Some("demo"), &mut no_reads).unwrap_err();
    assert!(matches!(err, Failure::Local(m) if m.contains("not a write id")));
    std::fs::remove_file(def).unwrap();
}

#[test]
fn a_negative_schema_version_is_refused_by_the_parser() {
    let parsed = <crate::cli::Cli as clap::Parser>::try_parse_from([
        "cardplan",
        "schema",
        "put",
        "risk",
        "-f",
        "d.json",
        "--if-version=-1",
    ]);
    assert!(parsed.is_err());
}

#[test]
fn an_apply_rerun_sends_the_saved_file_to_the_same_plan_and_version() {
    let file = temp_file(b"cards: []\n");
    let first = prepared(
        &[
            "apply",
            "-f",
            file.to_str().unwrap(),
            "--plan",
            "round4",
            "--if-version",
            "7",
        ],
        Some("demo"),
    );
    assert_eq!(
        first.write.path,
        "/api/v1/plans/demo/round4/apply?ifVersion=7"
    );
    assert_eq!(first.write.body, b"cards: []\n");
    assert_eq!(
        first.write.rerun,
        ["apply", "--plan=demo/round4", "--if-version=7"]
    );
    assert!(first.write.content);
    // Sent, and kept for a rerun, as YAML.
    assert_eq!(first.write.media, crate::write::Media::Yaml);
    let kept = crate::write::body_file(
        std::path::Path::new("d"),
        "https://plan.example",
        &first.write,
        "id-4",
    );
    assert_eq!(kept.extension().and_then(|e| e.to_str()), Some("yaml"));
    let saved = temp_file(&first.write.body);
    let line = crate::write::rerun_line("https://plan.example", &first.write, "id-4", Some(&saved));
    let words = shell_words(&line);
    let words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    // The plan file may change since; the rerun never reads it.
    std::fs::write(&file, b"cards: [x]\n").unwrap();
    let again = prepared(&words, Some("moved-elsewhere"));
    assert_eq!(again.write, first.write);
    assert_eq!(again.write_id, "id-4");
    for f in [file, saved] {
        std::fs::remove_file(f).unwrap();
    }
}

#[test]
fn apply_check_takes_no_write_id_and_lists_what_would_change() {
    for args in [
        vec![
            "apply",
            "-f",
            "x.yaml",
            "--plan",
            "r",
            "--check",
            "--write-id",
            "w",
        ],
        vec!["apply", "--plan", "r"],
    ] {
        let mut all = vec!["cardplan"];
        all.extend_from_slice(&args);
        assert!(Cli::parse_args(all).is_err(), "{args:?}");
    }
    let plan = target::plan("r", Some("demo")).unwrap();
    let none = json!({"version": 3, "changes": {"plan": [], "cards": {"added": [], "changed": [], "reserved": []}}});
    assert_eq!(
        plan::check_text(&plan, &none),
        "No changes to demo/r (version 3)\n"
    );
    let some = json!({"version": 3, "changes": {
        "plan": ["lanes"], "decisions": {"added": [4], "superseded": []},
        "cards": {"added": ["T21"], "changed": ["A1"],
                  "reserved": [{"card": "A1", "namespace": "adr", "value": "9"}]}}});
    assert_eq!(
        plan::check_text(&plan, &some),
        "Applying the file to demo/r (version 3) would change:\n  plan: lanes\n  decisions added: 4\n  cards added: T21\n  cards changed: A1\n  numbers reserved: A1 adr 9\n"
    );
}

/// An API that answers every request with `answer`, after checking it is a check.
struct Checked(crate::settings::Server, fn() -> crate::client::Answer);

impl Api for Checked {
    fn send(
        &self,
        method: Method,
        path: &str,
        _: Option<&[u8]>,
        write_id: Option<&str>,
    ) -> crate::client::Answer {
        assert_eq!(method, Method::Post);
        assert_eq!(path, "/api/v1/plans/demo/r/apply?check=1&ifVersion=2");
        assert_eq!(write_id, None);
        (self.1)()
    }

    fn send_as(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        write_id: Option<&str>,
        content_type: &str,
    ) -> crate::client::Answer {
        assert_eq!(content_type, "application/yaml");
        self.send(method, path, body, write_id)
    }

    fn server(&self) -> &crate::settings::Server {
        &self.0
    }
}

#[test]
fn apply_check_sends_no_write_id_and_refuses_an_answer_without_changes() {
    use crate::client::Answer;
    let server = crate::settings::Server::parse("https://plan.example").unwrap();
    let plan = target::plan("demo/r", None).unwrap();
    let unknown: fn() -> Answer = || Answer::Unknown {
        reason: "server answered 502".into(),
    };
    let api = Checked(server.clone(), unknown);
    match plan::check(&api, &plan, b"cards: []", Some(2)) {
        Err(Failure::Local(m)) => assert!(m.contains("writes nothing, so run it again"), "{m}"),
        other => panic!("{other:?}"),
    }
    let other: fn() -> Answer = || Answer::Definite {
        status: 200,
        body: br#"{"version": 2}"#.to_vec(),
    };
    let api = Checked(server, other);
    assert!(matches!(
        plan::check(&api, &plan, b"cards: []", Some(2)),
        Err(Failure::Local(_))
    ));
}
