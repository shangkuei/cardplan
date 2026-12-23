//! What a plugin's write hooks see on every route that writes cards.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{Caller, CardModule, Operation, ReadSpec, Reject, WriteContext};
use common::{SESSION, Server, server_with};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

/// Asks for both plan reads on every write, and keeps what `validate` saw.
struct Watcher(Seen);

impl CardModule for Watcher {
    fn name(&self) -> &'static str {
        "watcher"
    }
    fn every_type(&self) -> bool {
        true
    }
    fn reads(&self, _: Operation) -> Vec<ReadSpec> {
        vec![
            ReadSpec::PlanSettings,
            ReadSpec::PlanDecisions,
            ReadSpec::Groups { dimension: "cycle" },
        ]
    }
    fn validate(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        assert!(ctx.writer.now.ends_with('Z'), "{}", ctx.writer.now);
        let decisions = ctx.decisions.expect("the decisions it asked for");
        let groups = ctx.groups.expect("the groups it asked for");
        self.0.lock().unwrap().push(json!({
            "op": format!("{:?}", ctx.op),
            "code": ctx.card.code(),
            "actor": ctx.writer.actor,
            "session": ctx.writer.caller == Caller::Session,
            "write": ctx.writer.write_id,
            "lanes": ctx.plan.expect("the settings it asked for").lanes,
            "decisions": decisions.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(),
            "groups": groups.iter().map(|g| json!([g.key, g.closed])).collect::<Vec<_>>(),
            "data": ctx.data.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        }));
        Ok(())
    }
}

/// The server with the watcher, and plan `p1` with a lane, a current decision, a
/// superseded one and a reopened one, two cycles open to the project and one that is not.
async fn watched() -> (Server, Seen) {
    let seen = Seen::default();
    let s = server_with(vec![Box::new(Watcher(seen.clone()))]).await;
    for sql in [
        "INSERT INTO lane (plan_id, key, title, ord) VALUES (1, 'ui', 'UI', 1)",
        "INSERT INTO decision (id, plan_id, ord, title, body, superseded_by, reopened_at) VALUES
           (1, 1, 1, 'kept', 'b', NULL, NULL), (2, 1, 2, 'replaced', 'b', 1, NULL),
           (3, 1, 3, 'reopened', 'b', NULL, 't')",
        "INSERT INTO card_group (id, dimension, key, title, ord, closed_at) VALUES
           (1, 'cycle', 'w51', 'Week 51', 1, 't'), (2, 'cycle', 'w52', 'Week 52', 2, NULL),
           (3, 'cycle', 'far', 'Far', 3, NULL)",
        "INSERT INTO card_group_project (group_id, project_id) VALUES (1, 1), (2, 1), (3, 2)",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    (s, seen)
}

/// What the hooks saw of the one card write `key` made.
fn saw(op: &str, code: &str, key: &str, data: &[&str]) -> Value {
    json!({
        "op": op, "code": code, "actor": "owner", "session": false, "write": key,
        "lanes": ["ui"], "decisions": ["kept"],
        "groups": [["w51", true], ["w52", false]], "data": data,
    })
}

#[tokio::test]
async fn hooks_see_the_writer_and_their_reads_on_every_card_route() {
    let (s, seen) = watched().await;
    let card = "/api/v1/cards/demo/A1";
    let writes = [
        (
            "POST",
            "/api/v1/plans/demo/p1/cards".to_owned(),
            json!({"code": "N1", "title": "New", "fields": {"type": {"name": "op"}}}),
            saw("Create", "N1", "w0", &[]),
        ),
        (
            "PATCH",
            card.to_owned(),
            json!({"title": "Renamed", "ifVersion": {"title": 1}}),
            saw("Content", "A1", "w1", &["extra"]),
        ),
        (
            "POST",
            format!("{card}/links"),
            json!({"to": "N1", "kind": "start", "ifVersion": {"links": 1}}),
            saw("Content", "A1", "w2", &["extra"]),
        ),
        (
            "POST",
            format!("{card}/archive"),
            json!({"ifVersion": {"lifecycle": 1}}),
            saw("Archive", "A1", "w3", &["extra"]),
        ),
        (
            "POST",
            format!("{card}/unarchive"),
            json!({"ifVersion": {"lifecycle": 2}}),
            saw("Unarchive", "A1", "w4", &["extra"]),
        ),
        (
            "POST",
            format!("{card}/status"),
            json!({"note": "On hold", "ifVersion": {"workflow": 1}}),
            saw("Status", "A1", "w5", &["extra"]),
        ),
        (
            "PATCH",
            "/api/v1/cards/demo/N1".to_owned(),
            json!({"fields": {"type": {"name": "code"}}, "ifVersion": {"type": 1}}),
            saw("ChangeType", "N1", "w6", &["extra"]),
        ),
        (
            "PATCH",
            "/api/v1/cards/demo/N1".to_owned(),
            json!({"fields": {"lifecycle": {"merged_into": "A1"}}, "ifVersion": {"lifecycle": 1}}),
            saw("Merge", "N1", "w7", &["extra"]),
        ),
        (
            "PATCH",
            "/api/v1/cards/demo/N1".to_owned(),
            json!({"fields": {"lifecycle": {"merged_into": null}}, "ifVersion": {"lifecycle": 2}}),
            saw("Unmerge", "N1", "w8", &["extra"]),
        ),
    ];
    for (i, (method, uri, body, expected)) in writes.into_iter().enumerate() {
        let key = format!("w{i}");
        let (status, answer) = s
            .send(method, &uri, Some(&s.owner), Some(&key), Some(body))
            .await;
        assert!(status.is_success(), "{method} {uri}: {status} {answer}");
        assert_eq!(*seen.lock().unwrap(), [expected], "{method} {uri}");
        seen.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn hooks_see_a_session_and_a_plan_file_as_their_writers() {
    let (s, seen) = watched().await;
    let (status, answer) = s
        .send(
            "POST",
            "/api/v1/cards/demo/A1/status",
            Some(SESSION),
            Some("w1"),
            Some(json!({"to": "doing", "ifVersion": {"workflow": 1}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut expected = saw("Status", "A1", "w1", &["extra"]);
    expected["actor"] = json!("sess");
    expected["session"] = json!(true);
    assert_eq!(*seen.lock().unwrap(), [expected]);
    seen.lock().unwrap().clear();

    let file = "cards:
  - {code: A1, title: Renamed, versions: {title: 1}}
  - {code: T1, title: From a file, fields: {type: {name: op}}}
  - {code: T2, title: Merged, fields: {type: {name: op}, lifecycle: {merged_into: A1}}}
";
    let (status, answer) = s
        .post_text("/api/v1/plans/demo/p1/apply", &s.owner, Some("w2"), file)
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let expected = [
        saw("Content", "A1", "w2", &["extra"]),
        saw("Create", "T1", "w2", &[]),
        saw("Create", "T2", "w2", &[]),
        saw("Merge", "T2", "w2", &[]),
    ];
    assert_eq!(*seen.lock().unwrap(), expected);
}
