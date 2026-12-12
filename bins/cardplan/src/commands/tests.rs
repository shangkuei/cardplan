use super::*;
use clap::Parser as _;
use serde_json::json;

fn parse(args: &[&str]) -> Cli {
    let mut all = vec!["cardplan"];
    all.extend_from_slice(args);
    Cli::try_parse_from(all).unwrap()
}

fn prepared(args: &[&str], default: Option<&str>) -> Prepared {
    prepare(&parse(args).command, default).unwrap()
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
fn shell_words(line: &str) -> Vec<String> {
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
    let line = crate::write::rerun_line("https://plan.example", &first.write, "-id-9");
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
    let err = prepare(&cli.command, None).unwrap_err();
    assert!(matches!(err, Failure::Local(m) if m.contains("not a write id")));
}
