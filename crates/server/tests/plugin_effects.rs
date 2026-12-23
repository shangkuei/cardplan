//! What a plugin's hooks add to the inbox, and refuse, on every route that writes cards.

mod common;

use axum::http::StatusCode;
use cardplan_core::module::{CardModule, Effect, InboxKind, Reject, WriteContext};
use common::{Server, server_with};
use serde_json::{Value, json};

/// Adds two inbox items to every write, and refuses the title `No`.
struct Pager;

impl CardModule for Pager {
    fn name(&self) -> &'static str {
        "pager"
    }
    fn check(&self, ctx: &WriteContext<'_>) -> Result<(), Reject> {
        match ctx.new.title.as_str() {
            "No" => Err(Reject::new("pager", "pager.refused").with_detail("not this title")),
            _ => Ok(()),
        }
    }
    fn on_change(&self, ctx: &WriteContext<'_>) -> Result<Vec<Effect>, Reject> {
        let items = [(InboxKind::Todo, "look"), (InboxKind::Ask, "why")];
        let item = |(kind, word)| Effect::AddInbox {
            kind,
            text: format!("{word} {:?} {}", ctx.op, ctx.card.code()),
        };
        Ok(items.map(item).to_vec())
    }
}

const CARD: &str = "/api/v1/cards/demo/A1";
const CARDS: &str = "/api/v1/plans/demo/p1/cards";
const APPLY: &str = "/api/v1/plans/demo/p1/apply";

/// The server with the plugin, and every type listing it.
async fn paged() -> Server {
    let s = server_with(vec![Box::new(Pager)]).await;
    let types = json!({"types": {
        "code": {"schemas": ["extra"], "modules": ["pager"]},
        "op": {"schemas": [], "modules": ["pager"]},
    }});
    let body = json!({"definition": types, "ifVersion": 1});
    let uri = "/api/v1/schemas/demo/type";
    let (status, answer) = s.put(uri, &s.owner, "t0", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    s
}

/// The inbox items of the write `key`, each with the event it is tied to.
async fn items(s: &Server, key: &str) -> Vec<(String, i64, String, String, String)> {
    sqlx::query_as(
        "SELECT i.kind, i.seq, i.text, e.kind, c.code FROM inbox_item i
         JOIN event e ON e.id = i.event_id AND e.card_id = i.card_id
         JOIN card c ON c.id = i.card_id
         WHERE e.write_id = ? ORDER BY i.id",
    )
    .bind(key)
    .fetch_all(s.store.pool())
    .await
    .unwrap()
}

/// The two items a write of `code` makes, tied to its event of `kind`.
fn pair(op: &str, kind: &str, code: &str) -> Vec<(String, i64, String, String, String)> {
    [("todo", 0, "look"), ("ask", 1, "why")]
        .map(|(inbox, seq, word)| {
            let text = format!("{word} {op} {code}");
            (inbox.into(), seq, text, kind.into(), code.into())
        })
        .to_vec()
}

async fn card_row(s: &Server, code: &str) -> String {
    sqlx::query_scalar("SELECT fields FROM card WHERE code = ? AND project_id = 1")
        .bind(code)
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn every_card_route_ties_a_plugins_inbox_items_to_its_event() {
    let s = paged().await;
    let new = "/api/v1/cards/demo/N1";
    let merge = |to: Value, v: u64| json!({"fields": {"lifecycle": {"merged_into": to}}, "ifVersion": {"lifecycle": v}});
    let writes = [
        (
            "POST",
            CARDS.to_owned(),
            json!({"code": "N1", "title": "New", "fields": {"type": {"name": "op"}}}),
            pair("Create", "content", "N1"),
        ),
        (
            "PATCH",
            CARD.to_owned(),
            json!({"title": "Renamed", "ifVersion": {"title": 1}}),
            pair("Content", "content", "A1"),
        ),
        (
            "POST",
            format!("{CARD}/links"),
            json!({"to": "N1", "kind": "start", "ifVersion": {"links": 1}}),
            pair("Content", "link", "A1"),
        ),
        (
            "DELETE",
            format!("{CARD}/links"),
            json!({"to": "N1", "kind": "start", "ifVersion": {"links": 2}}),
            pair("Content", "link", "A1"),
        ),
        (
            "POST",
            format!("{CARD}/archive"),
            json!({"ifVersion": {"lifecycle": 1}}),
            pair("Archive", "content", "A1"),
        ),
        (
            "POST",
            format!("{CARD}/unarchive"),
            json!({"ifVersion": {"lifecycle": 2}}),
            pair("Unarchive", "content", "A1"),
        ),
        (
            "POST",
            format!("{CARD}/status"),
            json!({"note": "On hold", "ifVersion": {"workflow": 1}}),
            pair("Status", "status", "A1"),
        ),
        (
            "PATCH",
            new.to_owned(),
            json!({"fields": {"type": {"name": "code"}}, "ifVersion": {"type": 1}}),
            pair("ChangeType", "content", "N1"),
        ),
        (
            "PATCH",
            new.to_owned(),
            merge(json!("A1"), 1),
            pair("Merge", "content", "N1"),
        ),
        (
            "PATCH",
            new.to_owned(),
            merge(Value::Null, 2),
            pair("Unmerge", "content", "N1"),
        ),
    ];
    for (i, (method, uri, body, expected)) in writes.into_iter().enumerate() {
        let key = format!("w{i}");
        let (status, answer) = s
            .send(method, &uri, Some(&s.owner), Some(&key), Some(body))
            .await;
        assert!(status.is_success(), "{uri}: {answer}");
        assert_eq!(items(&s, &key).await, expected, "{uri}");
    }
}

#[tokio::test]
async fn an_inbox_item_alone_writes_an_event_and_leaves_the_card() {
    let s = paged().await;
    let before = card_row(&s, "A1").await;
    let (_, card) = s.get(CARD, &s.owner).await;
    let same = json!({"title": card["title"], "ifVersion": {"title": 1}});
    let (status, answer) = s
        .send("PATCH", CARD, Some(&s.owner), Some("w1"), Some(same))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(items(&s, "w1").await, pair("Content", "content", "A1"));
    let file = format!("cards: [{{code: A1, title: {}}}]", card["title"]);
    let (status, answer) = s.post_text(APPLY, &s.owner, Some("w2"), &file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["changes"]["cards"]["changed"], json!([]), "{answer}");
    assert_eq!(items(&s, "w2").await, pair("Content", "content", "A1"));
    assert_eq!(card_row(&s, "A1").await, before);
}

#[tokio::test]
async fn a_plan_file_ties_each_cards_items_to_that_cards_event() {
    let s = paged().await;
    let file = "cards:
  - {code: T1, title: One, fields: {type: {name: op}}}
  - {code: A1, title: Two}
  - {code: T2, title: Three, fields: {type: {name: op}, lifecycle: {merged_into: A1}}}
";
    let (status, answer) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    // Stored cards come first.
    let mut expected = pair("Content", "content", "A1");
    expected.extend(pair("Create", "content", "T1"));
    // A new card merges right after it is created, in one event.
    expected.extend(pair("Create", "content", "T2"));
    expected.extend(pair("Merge", "content", "T2"));
    for (i, item) in expected[4..].iter_mut().enumerate() {
        item.1 = i as i64;
    }
    assert_eq!(items(&s, "w1").await, expected);
}

#[tokio::test]
async fn a_plugins_refusal_answers_with_its_own_code() {
    let s = paged().await;
    let edit = json!({"title": "No", "ifVersion": {"title": 1}});
    let (status, err) = s
        .send("PATCH", CARD, Some(&s.owner), Some("w1"), Some(edit))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["code"], "pager.refused", "{err}");
    assert_eq!(err["detail"]["message"], "not this title", "{err}");
}
