//! Applying the cards of a plan file: upserted by code in one batch, whatever the order.

mod common;

use axum::http::StatusCode;
use common::server;
use serde_json::{Value, json};

const APPLY: &str = "/api/v1/plans/demo/p1/apply";
const CHECK: &str = "/api/v1/plans/demo/p1/apply?check=1";

/// A card of the plan read back by code.
async fn card(s: &common::Server, code: &str) -> Value {
    let (status, body) = s.get(&format!("/api/v1/cards/demo/{code}"), &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn added(body: &Value) -> &Value {
    &body["changes"]["cards"]["added"]
}

#[tokio::test]
async fn new_cards_and_their_links_do_not_depend_on_the_files_order() {
    let forward = "cards:
  - {code: T21, title: Build, fields: {type: {name: code}, links: {items: [{to: D5, kind: finish}]}}}
  - {code: D5, title: Decide, fields: {type: {name: op}}}
";
    let backward = "cards:
  - {code: D5, title: Decide, fields: {type: {name: op}}}
  - {code: T21, title: Build, fields: {type: {name: code}, links: {items: [{to: D5, kind: finish}]}}}
";
    let mut results = Vec::new();
    for file in [forward, backward] {
        let s = server().await;
        let (status, checked) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::OK, "{checked}");
        let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(checked["changes"], body["changes"]);
        assert_eq!(added(&body), &json!(["D5", "T21"]));
        let t21 = card(&s, "T21").await;
        let d5 = card(&s, "D5").await;
        results.push((
            t21["id"].clone(),
            d5["id"].clone(),
            t21["fields"]["links"].clone(),
        ));
        // One content event per new card, no plan event.
        let payloads = s.payloads().await;
        let applied: Vec<&Value> = payloads.iter().filter(|p| p["op"] == "apply").collect();
        assert_eq!(applied.len(), 2, "{payloads:?}");
    }
    assert_eq!(results[0], results[1]);
}

#[tokio::test]
async fn an_exported_card_applies_back_with_no_change_and_edits_by_code() {
    let s = server().await;
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let events = s.events().await.len();
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w1"),
            std::str::from_utf8(&text).unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["cards"],
        json!({"added": [], "changed": []})
    );
    assert_eq!(s.events().await.len(), events);
    let file = "cards: [{code: A1, title: Renamed, fields: {extra: {model: m2}}}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!(["A1"]));
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["title"], "Renamed");
    assert_eq!(a1["fields"]["extra"]["model"], "m2");
    // Applied again, the same file changes nothing.
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w3"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]));
}

#[tokio::test]
async fn a_batch_is_refused_whole() {
    let s = server().await;
    for (file, status, path) in [
        (
            "cards: [{code: B1, title: t, fields: {type: {name: code}}}]",
            409,
            "/cards/0/code",
        ),
        (
            "cards: [{code: N1, fields: {type: {name: code}}}]",
            422,
            "/cards/0/title",
        ),
        (
            "cards: [{code: N1, title: t}, {code: N1, title: t}]",
            422,
            "/cards/1/code",
        ),
        (
            "cards: [{code: A1, fields: {workflow: {state: done}}}]",
            422,
            "/cards/0/fields/workflow",
        ),
        (
            "cards: [{code: A1, reserved: [{namespace: adr, value: '1'}]}]",
            422,
            "/cards/0/reserved",
        ),
        (
            "cards: [{code: A1, fields: {lifecycle: {merged_into: B1}}}]",
            422,
            "/cards/0/fields/lifecycle/merged_into",
        ),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}, links: {items: [{to: ZZ, kind: start}]}}}]",
            422,
            "/cards/0/fields/links/items/0/to",
        ),
    ] {
        let (got, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(got.as_u16(), status, "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
    let (_, body) = s
        .post_text(
            CHECK,
            &s.owner,
            None,
            "cards: [{code: B1, title: t, fields: {type: {name: code}}}]",
        )
        .await;
    assert_eq!(body["detail"]["plan"], "p2", "{body}");
    // A cycle made of two new cards is found whatever their order; nothing is written.
    let file = "cards:
  - {code: N2, title: t, fields: {type: {name: code}, links: {items: [{to: N1, kind: start}]}}}
  - {code: N1, title: t, fields: {type: {name: code}, links: {items: [{to: N2, kind: start}]}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "link_cycle", "{body}");
    let (status, _) = s.get("/api/v1/cards/demo/N1", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
