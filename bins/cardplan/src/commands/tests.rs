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
    assert_eq!(again.write_id.as_deref(), Some("id-1"));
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
