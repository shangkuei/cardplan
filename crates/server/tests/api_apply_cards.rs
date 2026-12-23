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
        // A new card's content is its starting point, not a change.
        assert!(applied.iter().all(|p| p.get("changes").is_none()));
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
        json!({"added": [], "changed": [], "reserved": []})
    );
    assert_eq!(s.events().await.len(), events);
    let file = "cards: [{code: A1, title: Renamed, fields: {extra: {model: m2}}}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!(["A1"]));
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["title"], "Renamed");
    assert_eq!(a1["fields"]["extra"]["model"], "m2");
    assert_eq!(
        s.payloads().await.last().unwrap(),
        &json!({"op": "apply", "changes": [
            {"path": "title", "from": "A1", "to": "Renamed"},
            {"path": "extra.model", "from": "m1", "to": "m2"}
        ]})
    );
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
            "cards: [{code: A1, fields: {code: {value: A9}}}]",
            422,
            "/cards/0/fields/code",
        ),
        (
            "cards: [{code: A1, fields: {audit: {updated_at: t}}}]",
            422,
            "/cards/0/fields/audit",
        ),
        ("cards: [{code: A1, title: '  '}]", 422, "/cards/0/title"),
        (
            "cards: [{code: A1, reserved: [{namespace: Adr, value: '1'}]}]",
            422,
            "/cards/0/reserved/0/namespace",
        ),
        (
            "cards: [{code: A1, reserved: [{namespace: adr, value: '1'}, {namespace: adr, value: ' 1'}]}]",
            422,
            "/cards/0/reserved/1",
        ),
        (
            "cards: [{code: A1, fields: {lifecycle: {merged_into: ZZ}}}]",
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

/// Runs `sql` on the server's store.
async fn sql(s: &common::Server, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(s.store.pool())
        .await
        .unwrap();
}

/// A stored card of plan `plan` with `extra` fields, written as raw SQL.
fn stored(id: i64, code: &str, plan: i64, extra: &str) -> String {
    format!(
        r#"INSERT INTO card (id, title, fields) VALUES ({id}, '{code}',
             '{{"code": {{"_v": 1, "value": "{code}"}}, "plan": {{"_v": 1, "project_id": 1, "plan_id": {plan}}},
               "type": {{"_v": 1, "name": "code"}}, "workflow": {{"_v": 1, "state": "todo"}},
               "audit": {{"updated_at": "2026-12-10T08:00:00.000Z"}}{extra}}}')"#
    )
}

#[tokio::test]
async fn an_export_with_links_merges_archives_and_numbers_applies_back_unchanged() {
    let s = server().await;
    // A link into another plan and one to a card that is gone; a merged card; an
    // archived card; a live and a released number.
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": [{"to": 2, "kind": "start"}, {"to": 99, "kind": "finish"}]}"#,
        ),
    )
    .await;
    sql(
        &s,
        &stored(
            4,
            "A3",
            1,
            r#", "lifecycle": {"_v": 1, "merged_into": 1},
        "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    sql(
        &s,
        &stored(
            5,
            "A4",
            1,
            r#", "lifecycle": {"_v": 1, "archived_at": "2026-12-10T09:00:00.000Z"},
        "links": {"_v": 1, "items": [{"to": 1, "kind": "start"}]}"#,
        ),
    )
    .await;
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('adr', '7', '7', 1, 't1', NULL), ('adr', '8', '8', 1, 't2', 't3')",
    )
    .await;
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let text = std::str::from_utf8(&text).unwrap();
    assert!(text.contains("merged_into: A1"), "{text}");
    let events = s.events().await.len();
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), text).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["cards"],
        json!({"added": [], "changed": [], "reserved": []})
    );
    assert_eq!(s.events().await.len(), events);
    // An apply does not archive or unarchive.
    for file in [
        "cards: [{code: A4, fields: {lifecycle: {archived_at: null}}}]",
        "cards: [{code: A1, fields: {lifecycle: {archived_at: '2026-12-10T09:00:00.000Z'}}}]",
        "cards: [{code: N1, title: t, fields: {type: {name: code}, lifecycle: {archived_at: '2026-12-10T09:00:00.000Z'}}}]",
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(
            body["detail"]["path"], "/cards/0/fields/lifecycle/archived_at",
            "{file}: {body}"
        );
    }
    // A merge the lifecycle leaves out is kept.
    let file = "cards: [{code: A3, fields: {lifecycle: {archived_at: null}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]), "{body}");
    // Numbers the file leaves out are kept.
    let file = "cards: [{code: A1, reserved: []}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["reserved"], json!([]), "{body}");
    // A changed list may not keep the link to the card that is gone.
    let file = "cards: [{code: A2, fields: {links: {items: [{to: null, kind: finish}]}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["detail"]["path"], "/cards/0/fields/links/items/0/to",
        "{body}"
    );
}

#[tokio::test]
async fn bad_stored_data_on_an_unrelated_card_does_not_refuse_the_batch() {
    let s = server().await;
    // A card in a state its workflow does not have, linked to nothing in the file.
    sql(
        &s,
        &stored(
            3,
            "Z9",
            2,
            r#", "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    sql(
        &s,
        r#"UPDATE card SET fields = json_set(fields, '$.workflow.state', 'gone') WHERE id = 3"#,
    )
    .await;
    let file = "cards:
  - {code: A1, title: Renamed}
  - {code: N1, title: t, fields: {type: {name: code}, links: {items: [{to: A1, kind: start}]}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["cards"],
        json!({"added": ["N1"], "changed": ["A1"], "reserved": []})
    );
}

#[tokio::test]
async fn a_cycle_through_a_stored_card_outside_the_file_is_refused() {
    let s = server().await;
    // Stored A2 → A1; the file links A1 → N1 → A2.
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": [{"to": 1, "kind": "start"}]}"#,
        ),
    )
    .await;
    let file = "cards:
  - {code: A1, fields: {links: {items: [{to: N1, kind: start}]}}}
  - {code: N1, title: t, fields: {type: {name: code}, links: {items: [{to: A2, kind: start}]}}}
";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "link_cycle", "{body}");
}

#[tokio::test]
async fn rows_after_the_cards_may_name_a_card_the_file_adds() {
    let s = server().await;
    // A phase the file adds may place a card it adds; the title is stored trimmed.
    let file = "phases: [{key: read, title: Reading}]
cards: [{code: N1, title: '  New  ', fields: {type: {name: code}, plan: {phase: read}}}]
milestones: [{code: M1, title: Gate, deps: [N1]}]
findings: [{ord: 1, item: i, result: new, card: N1}]
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["milestones"]["added"],
        json!(["M1"]),
        "{body}"
    );
    assert_eq!(body["changes"]["findings"]["added"], json!([1]), "{body}");
    let n1 = card(&s, "N1").await;
    assert_eq!(n1["title"], "New");
    assert_eq!(n1["fields"]["plan"]["phase"], "read");
}

#[tokio::test]
async fn a_links_group_must_hold_a_list_and_cards_lock_the_workflow() {
    let s = server().await;
    for file in [
        "cards: [{code: A1, fields: {links: null}}]",
        "cards: [{code: A1, fields: {links: {items: {}}}}]",
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["code"], "field_invalid", "{file}: {body}");
    }
    // A group with no list sets nothing, as on a create.
    let (status, body) = s
        .post_text(
            CHECK,
            &s.owner,
            None,
            "cards: [{code: A1, fields: {links: {}}}]",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]), "{body}");
    // A plan with no cards may change its workflow, but not while the file adds cards
    // that would start in the old one.
    sql(
        &s,
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
             VALUES (4, 1, 'p3', 'P3', 1, 't', 't')",
    )
    .await;
    let uri = "/api/v1/plans/demo/p3/apply?check=1";
    let file = "plan: {workflows: {default: deferrable}}
cards: [{code: N1, title: t, fields: {type: {name: code}}}]
";
    let (status, body) = s.post_text(uri, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "workflow_locked", "{body}");
    let (status, body) = s
        .post_text(
            uri,
            &s.owner,
            None,
            "plan: {workflows: {default: deferrable}}",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn only_a_recorded_decision_locks_a_cards_type() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    // A status event alone (a card moved back to the start) leaves the type open.
    sql(
        &s,
        "INSERT INTO event (write_id, kind, project_id, plan_id, card_id, from_state,
               to_state, actor, via, created_at)
             VALUES ('x', 'status', 1, 1, 3, 'doing', 'todo', 'owner', 'api', 't')",
    )
    .await;
    let file = "cards: [{code: A2, fields: {type: {name: op}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!(["A2"]));
    // A decision recorded while the card was in another plan counts too.
    sql(
        &s,
        "INSERT INTO decision (plan_id, ord, title, body, card_id)
             VALUES (2, 1, 't', 'b', 3)",
    )
    .await;
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["card"], "A2", "{body}");
}

#[tokio::test]
async fn a_field_error_names_its_card_in_every_path() {
    let s = server().await;
    let file = "cards: [{code: A1}, {code: N1, title: t, fields: {type: {name: code}, extra: {model: 3}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["card"], "N1", "{body}");
    let path = body["detail"]["path"].as_str().unwrap();
    assert!(path.starts_with("/cards/1/fields/extra"), "{body}");
    for e in body["detail"]["errors"].as_array().unwrap() {
        assert!(
            e["path"].as_str().unwrap().starts_with("/cards/1/"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_changed_card_logs_its_links_and_new_cards_need_a_type_and_live_targets() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A4",
            1,
            r#", "lifecycle": {"_v": 1, "archived_at": "2026-12-10T09:00:00.000Z"},
            "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    for (file, path) in [
        ("cards: [{code: N1, title: t}]", "/cards/0/fields/type"),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: ''}}}]",
            "/cards/0/fields/type",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        let got = body["detail"]["path"].as_str().unwrap_or_default();
        assert!(got.starts_with(path), "{file}: {body}");
    }
    // A link to an archived card is refused as on a create, naming the card.
    let file = "cards: [{code: N1, title: t, fields: {type: {name: code}, links: {items: [{to: A4, kind: start}]}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        (&body["code"], &body["detail"]["card"]),
        (&json!("card_archived"), &json!("N1"))
    );
    let file = "cards:
  - {code: A1, fields: {links: {items: [{to: B1, kind: finish}]}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let payloads = s.payloads().await;
    let last = payloads.last().unwrap();
    assert_eq!(last["op"], "apply", "{payloads:?}");
    assert_eq!(
        last["links"],
        json!({"added": [{"to": 2, "kind": "finish"}], "removed": []})
    );
}

#[tokio::test]
async fn an_apply_keeps_status_and_a_stored_title_as_exported() {
    let s = server().await;
    // A card in progress, with a title today's rule refuses.
    let long = "x".repeat(250);
    sql(
        &s,
        &format!(
            "UPDATE card SET title = '{long}',
               fields = json_set(fields, '$.workflow.state', 'doing') WHERE id = 1"
        ),
    )
    .await;
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w1"),
            std::str::from_utf8(&text).unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]), "{body}");
    let file = format!("cards: [{{code: A1, title: {long}, fields: {{extra: {{model: m2}}}}}}]");
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), &file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["fields"]["workflow"]["state"], "doing", "{a1}");
    assert_eq!(a1["fields"]["extra"]["model"], "m2", "{a1}");
    // A code of another plan is refused by an apply as by a check.
    let (status, body) = s
        .post_text(APPLY, &s.owner, Some("w3"), "cards: [{code: B1, title: t}]")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn a_rows_refusal_names_its_card_and_data_schemas_replace_whole() {
    let s = server().await;
    let (status, body) = s
        .post_text(
            CHECK,
            &s.owner,
            None,
            "cards: [{code: A1, fields: {workflow: {state: done}}}]",
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["card"], "A1", "{body}");
    // Another plan's code answers its conflict before the row's own errors.
    let (status, body) = s
        .post_text(CHECK, &s.owner, None, "cards: [{code: B1, title: ''}]")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    // A data schema the file writes replaces the stored one whole.
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w"),
            "cards: [{code: A1, fields: {extra: {}}}]",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let a1 = card(&s, "A1").await;
    assert!(a1["fields"]["extra"].get("model").is_none(), "{a1}");
}

#[tokio::test]
async fn a_file_merges_and_unmerges_cards_by_code() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1, "merged_into": 1},
        "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    // Unmerge A2, merge A1 into a card the file adds, in either order.
    let file = "cards:
  - {code: N1, title: t, fields: {type: {name: code}}}
  - {code: A2, fields: {lifecycle: {merged_into: null}}}
  - {code: A1, fields: {lifecycle: {merged_into: N1}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["cards"]["changed"],
        json!(["A1", "A2"]),
        "{body}"
    );
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["fields"]["lifecycle"]["merged_into"], "N1", "{a1}");
    let a2 = card(&s, "A2").await;
    assert!(a2["fields"]["lifecycle"]["merged_into"].is_null(), "{a2}");
    let payloads = s.payloads().await;
    assert!(
        payloads
            .iter()
            .any(|p| p["merged_into"] == json!({"from": null, "to": 4})),
        "{payloads:?}"
    );
    // A new card may merge into another the file adds.
    let file = "cards:
  - {code: N3, title: t, fields: {type: {name: code}, lifecycle: {merged_into: N2}}}
  - {code: N2, title: t, fields: {type: {name: code}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let n3 = card(&s, "N3").await;
    assert_eq!(n3["fields"]["lifecycle"]["merged_into"], "N2", "{n3}");
    // Its merge is indexed, as merge chains are read from the index.
    let id = n3["id"].as_i64().unwrap();
    let into = card(&s, "N2").await["id"].to_string();
    assert!(
        s.index(id)
            .await
            .contains(&("lifecycle.merged_into".to_owned(), into)),
        "{:?}",
        s.index(id).await
    );
    // Merges may not loop, made by the file alone or through a stored merge.
    let file = "cards:
  - {code: N1, fields: {lifecycle: {merged_into: A2}}}
  - {code: A2, fields: {lifecycle: {merged_into: N1}}}
";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let file = "cards: [{code: N2, fields: {lifecycle: {merged_into: N3}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["card"], "N2", "{body}");
}

#[tokio::test]
async fn a_merge_that_moves_an_active_card_is_refused() {
    let s = server().await;
    sql(
        &s,
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'doing') WHERE id = 1",
    )
    .await;
    let file = "cards: [{code: A1, fields: {lifecycle: {merged_into: B1}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        (&body["code"], &body["detail"]["path"]),
        (
            &json!("card_active"),
            &json!("/cards/0/fields/lifecycle/merged_into")
        ),
        "{body}"
    );
    // An active card merged before (with force) is not unmerged by a file either.
    sql(
        &s,
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.merged_into', 2) WHERE id = 1",
    )
    .await;
    let file = "cards: [{code: A1, fields: {lifecycle: {merged_into: null}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        (&body["code"], &body["detail"]["path"]),
        (
            &json!("card_active"),
            &json!("/cards/0/fields/lifecycle/merged_into")
        ),
        "{body}"
    );
    assert_eq!(body["detail"]["card"], "A1", "{body}");
    assert!(
        body["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("--unmerge"),
        "{body}"
    );
    // A stale workflow version in the file does not turn that into a conflict.
    let mut versions = card(&s, "A1").await["versions"].clone();
    versions["workflow"] = json!(0);
    let v = serde_json::to_string(&versions).unwrap();
    let file = format!(
        "cards: [{{code: A1, versions: {v}, fields: {{lifecycle: {{merged_into: null}}}}}}]"
    );
    let (status, body) = s.post_text(CHECK, &s.owner, None, &file).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("card_active")),
        "{body}"
    );
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["fields"]["workflow"]["state"], "doing", "{a1}");
}

#[tokio::test]
async fn numbers_follow_the_reservation_rules() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1, "merged_into": 1},
        "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('adr', '7', '7', 1, 't1', NULL), ('adr', '8', '8', 1, 't2', 't3')",
    )
    .await;
    // The same card's live number is no change; a new one, for a new card too, is taken.
    let file = "cards:
  - {code: A1, reserved: [{namespace: adr, value: '7'}, {namespace: adr, value: '9'}]}
  - {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: rfc, value: '1'}]}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["changes"]["cards"]["reserved"],
        json!([
            {"card": "A1", "namespace": "adr", "value": "9"},
            {"card": "N1", "namespace": "rfc", "value": "1"},
        ])
    );
    let (_, list) = s.get("/api/v1/reservations?namespace=rfc", &s.owner).await;
    assert!(list.to_string().contains("N1"), "{list}");
    // A number released, or another card's, is a conflict; nothing else is written.
    for (key, file) in [
        (
            "w2",
            "cards: [{code: A1, reserved: [{namespace: adr, value: '8'}]}]",
        ),
        (
            "w3",
            "cards: [{code: N2, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: '9'}]}]",
        ),
    ] {
        let (status, body) = s.post_text(APPLY, &s.owner, Some(key), file).await;
        assert_eq!(status, StatusCode::CONFLICT, "{file}: {body}");
    }
    let (status, _) = s.get("/api/v1/cards/demo/N2", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A merged card takes no new number.
    let file = "cards: [{code: A2, reserved: [{namespace: adr, value: '10'}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("card_merged")),
        "{body}"
    );
}

#[tokio::test]
async fn merge_and_number_refusals_follow_the_card_rules() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A4",
            1,
            r#", "lifecycle": {"_v": 1, "archived_at": "2026-12-10T09:00:00.000Z"},
        "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    sql(&s, "UPDATE plan SET status = 'archived' WHERE id = 2").await;
    for (file, code) in [
        (
            "cards: [{code: A1, fields: {lifecycle: {merged_into: A4}}}]",
            "card_archived",
        ),
        (
            "cards: [{code: A1, fields: {lifecycle: {merged_into: B1}}}]",
            "plan_archived",
        ),
        (
            "cards: [{code: A1, fields: {lifecycle: {merged_into: A1}}}]",
            "field_invalid",
        ),
        (
            "cards: [{code: A4, reserved: [{namespace: adr, value: '1'}]}]",
            "card_archived",
        ),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}, lifecycle: {merged_into: A1}}, reserved: [{namespace: adr, value: '1'}]}]",
            "card_merged",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["code"], code, "{file}: {body}");
    }
    sql(&s, "UPDATE plan SET status = 'active' WHERE id = 2").await;
    // A number taken already is the reservation conflict, in a check too, writing nothing.
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('adr', '8', '8', 2, 't2', NULL)",
    )
    .await;
    let events = s.events().await.len();
    let file = "cards: [{code: A1, title: Renamed, reserved: [{namespace: adr, value: '8'}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        (
            &body["detail"]["constraint"],
            &body["detail"]["path"],
            &body["detail"]["card"]
        ),
        (
            &json!("reservation_taken"),
            &json!("/cards/0/reserved/0"),
            &json!("A1")
        ),
        "{body}"
    );
    assert_eq!(s.events().await.len(), events);
    assert_eq!(card(&s, "A1").await["title"], "A1");
    // Unmerging a card and giving it a number in one file; one event per number.
    sql(
        &s,
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.merged_into', 2) WHERE id = 1",
    )
    .await;
    let file = "cards: [{code: A1, fields: {lifecycle: {merged_into: null}}, reserved: [{namespace: adr, value: '1'}, {namespace: rfc, value: '1'}]}]";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let kinds: Vec<String> = s
        .events()
        .await
        .into_iter()
        .skip(events)
        .map(|e| e.0)
        .collect();
    assert_eq!(
        kinds,
        ["content", "reservation", "reservation"],
        "{kinds:?}"
    );
}

#[tokio::test]
async fn a_merge_stored_as_a_whole_float_counts() {
    let s = server().await;
    sql(
        &s,
        &stored(
            3,
            "A2",
            1,
            r#", "lifecycle": {"_v": 1, "merged_into": 1.0},
        "links": {"_v": 1, "items": []}"#,
        ),
    )
    .await;
    let file = "cards: [{code: A1, fields: {lifecycle: {merged_into: A2}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    // As stored, it applies back as no change.
    let file = "cards: [{code: A2, fields: {lifecycle: {merged_into: A1}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]), "{body}");
}

#[tokio::test]
async fn live_numbers_apply_back_as_stored_and_are_not_respelled() {
    let s = server().await;
    // A number stored before today's rules: a namespace the CLI took later.
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('help', 'Rx9', 'RX9', 1, 't1', NULL)",
    )
    .await;
    let file = "cards: [{code: A1, reserved: [{namespace: help, value: Rx9}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('adr', 'Rx9', 'RX9', 1, 't1', NULL)",
    )
    .await;
    // Padding is trimmed, as a reservation trims it: the stored spelling, no change.
    let file = "cards: [{code: A1, reserved: [{namespace: adr, value: ' Rx9 '}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["reserved"], json!([]), "{body}");
    // A number once per file, blamed on the later card by code whatever the order.
    for file in [
        "cards: [{code: A1, reserved: [{namespace: rfc, value: '5'}]}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: rfc, value: '5'}]}]",
        "cards: [{code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: rfc, value: '5'}]}, {code: A1, reserved: [{namespace: rfc, value: '5'}]}]",
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["detail"]["card"], "N1", "{body}");
    }
    // A number live on a card listed as exported is blamed on the other card that names
    // it, new or stored, earlier or later by code, with the reservation conflict.
    sql(&s, &stored(3, "A2", 1, "")).await;
    for (file, path, code) in [
        (
            "cards: [{code: A0, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}, {code: A1, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/0/reserved/0",
            "A0",
        ),
        (
            "cards: [{code: A1, reserved: [{namespace: adr, value: Rx9}]}, {code: A0, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/1/reserved/0",
            "A0",
        ),
        (
            "cards: [{code: A1, reserved: [{namespace: adr, value: Rx9}]}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/1/reserved/0",
            "N1",
        ),
        (
            "cards: [{code: A2, reserved: [{namespace: adr, value: Rx9}]}, {code: A1, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/0/reserved/0",
            "A2",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::CONFLICT, "{file}: {body}");
        assert_eq!(
            (
                &body["detail"]["constraint"],
                &body["detail"]["path"],
                &body["detail"]["card"]
            ),
            (&json!("reservation_taken"), &json!(path), &json!(code)),
            "{file}: {body}"
        );
    }
    // A number held outside the file is the reservation conflict, however many cards name
    // it: blamed on the first card by code. A released number is held too.
    sql(
        &s,
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at)
             VALUES ('adr', 'Q7', 'Q7', 1, 't1', 't2')",
    )
    .await;
    for (file, path, code) in [
        (
            "cards: [{code: N2, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Q7}]}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Q7}]}]",
            "/cards/1/reserved/0",
            "N1",
        ),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}, {code: N2, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/0/reserved/0",
            "N1",
        ),
        (
            "cards: [{code: N2, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/1/reserved/0",
            "N1",
        ),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}, {code: A2, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/1/reserved/0",
            "A2",
        ),
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}, {namespace: adr, value: Rx9}]}]",
            "/cards/0/reserved/0",
            "N1",
        ),
        // A repeat is a check over all entries: it answers before a card earlier by code
        // is refused.
        (
            "cards: [{code: M1, title: t, fields: {type: {name: code}, links: {items: [{to: M1, kind: start}]}}}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}, {code: N2, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]",
            "/cards/1/reserved/0",
            "N1",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::CONFLICT, "{file}: {body}");
        assert_eq!(
            (
                &body["detail"]["constraint"],
                &body["detail"]["path"],
                &body["detail"]["card"]
            ),
            (&json!("reservation_taken"), &json!(path), &json!(code)),
            "{file}: {body}"
        );
    }
    // Named once, the number is that card's own reservation, after the earlier card.
    let file = "cards: [{code: M1, title: t, fields: {type: {name: code}, links: {items: [{to: M1, kind: start}]}}}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: adr, value: Rx9}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["card"], "M1", "{body}");
    // The holder listing its own number twice is still the repeat.
    let file = "cards: [{code: A1, reserved: [{namespace: adr, value: Rx9}, {namespace: adr, value: Rx9}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["path"], "/cards/0/reserved/1", "{body}");
    let file = "cards: [{code: A1, reserved: [{namespace: adr, value: rx9}]}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["detail"]["path"], "/cards/0/reserved/0/value",
        "{body}"
    );
    // A merge and new numbers: a check answers what the apply does.
    let file = "cards: [{code: A1, fields: {lifecycle: {merged_into: B1}}}, {code: N1, title: t, fields: {type: {name: code}}, reserved: [{namespace: rfc, value: '2'}]}]";
    let (_, checked) = s.post_text(CHECK, &s.owner, None, file).await;
    let (status, applied) = s.post_text(APPLY, &s.owner, Some("w"), file).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(checked["changes"], applied["changes"]);
    assert_eq!(applied["changes"]["cards"]["changed"], json!(["A1"]));
}

#[tokio::test]
async fn exported_card_versions_refuse_a_file_older_than_the_card() {
    let s = server().await;
    let (_, _, text) = s.get_raw("/api/v1/plans/demo/p1/export", &s.owner).await;
    let text = String::from_utf8(text).unwrap();
    let doc: Value = serde_saphyr::from_str(&text).unwrap();
    let versions = doc["cards"][0]["versions"].clone();
    assert_eq!(doc["cards"][0]["code"], "A1");
    assert_eq!(versions, card(&s, "A1").await["versions"]);
    // The card changes after the export.
    let (status, body) = s
        .send(
            "PATCH",
            "/api/v1/cards/demo/A1",
            Some(&s.owner),
            Some("e1"),
            Some(json!({"title": "Edited", "ifVersion": {"title": versions["title"]}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The exported file would write the old title back: a conflict, in a check too,
    // naming the card and the versions it holds now.
    for (uri, key) in [(CHECK, None), (APPLY, Some("w1"))] {
        let (status, body) = s.post_text(uri, &s.owner, key, &text).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "version_conflict", "{body}");
        assert_eq!(body["detail"]["card"], "A1", "{body}");
        assert_eq!(
            body["detail"]["mismatches"],
            json!([{"key": "title", "expected": 1, "actual": 2}]),
            "{body}"
        );
        assert_eq!(body["detail"]["versions"]["title"], 2, "{body}");
    }
    assert_eq!(card(&s, "A1").await["title"], "Edited");
    // Only what the file changes is checked: old versions with no change pass.
    let old = serde_json::to_string(&versions).unwrap();
    let file = format!("cards: [{{code: A1, title: Edited, versions: {old}}}]");
    let (status, body) = s.post_text(CHECK, &s.owner, None, &file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A group the card did not have when exported is version 0 there.
    let file = "cards: [{code: A1, versions: {title: 2}, fields: {lifecycle: {merged_into: B1}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    // A file applies again after its own apply; a data group changed since is a conflict.
    let now = serde_json::to_string(&card(&s, "A1").await["versions"]).unwrap();
    let file = format!("cards: [{{code: A1, versions: {now}, fields: {{extra: {{model: m2}}}}}}]");
    for key in ["w2", "w3"] {
        let (status, body) = s.post_text(APPLY, &s.owner, Some(key), &file).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let file = format!("cards: [{{code: A1, versions: {now}, fields: {{extra: {{model: m3}}}}}}]");
    let (status, body) = s.post_text(CHECK, &s.owner, None, &file).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"]["mismatches"][0]["key"], "extra", "{body}");
    // A stale file that a later check refuses (here a link to itself) answers the
    // conflict first, as a card edit checks versions before links.
    let file = format!(
        "cards: [{{code: A1, versions: {now}, fields: {{extra: {{model: m4}}, links: {{items: [{{to: A1, kind: start}}]}}}}}}]"
    );
    let (status, body) = s.post_text(CHECK, &s.owner, None, &file).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    // The group its own apply changed, sent as stored, is not checked: the real refusal.
    let mine = file.replace("m4", "m2");
    let (status, body) = s.post_text(CHECK, &s.owner, None, &mine).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let file = file.replace(&format!("versions: {now}, "), "");
    let (status, body) = s.post_text(CHECK, &s.owner, None, &file).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    // Without versions, or with null, nothing is checked.
    for file in [
        "cards: [{code: A1, title: Again}]",
        "cards: [{code: A1, title: Again, versions: null}]",
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::OK, "{file}: {body}");
    }
    // A new card's versions are not read (a file from another plan or server).
    let file = "cards: [{code: N1, title: t, versions: {title: 7}, fields: {type: {name: code}}}]";
    let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Versions are a map of whole numbers.
    for (file, path) in [
        ("cards: [{code: A1, versions: [1]}]", "/cards/0/versions"),
        (
            "cards: [{code: A1, versions: {title: -1}}]",
            "/cards/0/versions/title",
        ),
        (
            "cards: [{code: A1, versions: {title: '1'}}]",
            "/cards/0/versions/title",
        ),
    ] {
        let (status, body) = s.post_text(CHECK, &s.owner, None, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
        assert_eq!(body["detail"]["path"], path, "{file}: {body}");
    }
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_refuses_its_cards_by_code() {
    let s = server().await;
    // A stored card of a type whose schemas are all defined, to move onto the type.
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w0"),
            "cards: [{code: O1, title: t, fields: {type: {name: op}}}]",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sql(
        &s,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}, "op": {"schemas": []}}}'
           WHERE name = 'type' AND plan_id IS NULL"#,
    )
    .await;
    let issues = json!([{"reason": "unknown_schema", "detail": "later",
                         "path": "/types/code/schemas/1"}]);
    let events = s.events().await.len();
    // A new card of the type, a stored card of it (even when the file moves it to
    // another type), a stored card moved onto it, and a new card after one that applies.
    for (file, code) in [
        (
            "cards: [{code: N1, title: t, fields: {type: {name: code}}}]",
            "N1",
        ),
        ("cards: [{code: A1, title: Renamed}]", "A1"),
        // An entry that changes nothing, or only gives a number, is refused too.
        ("cards: [{code: A1}]", "A1"),
        (
            "cards: [{code: A1, reserved: [{namespace: adr, value: '9'}]}]",
            "A1",
        ),
        ("cards: [{code: A1, fields: {type: {name: op}}}]", "A1"),
        ("cards: [{code: O1, fields: {type: {name: code}}}]", "O1"),
        (
            "cards:
  - {code: N2, title: t, fields: {type: {name: op}}}
  - {code: N3, title: t, fields: {type: {name: code}, later: {x: 1}}}",
            "N3",
        ),
    ] {
        for (url, key) in [(CHECK, None), (APPLY, Some("w"))] {
            let (status, body) = s.post_text(url, &s.owner, key, file).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{file}: {body}");
            assert_eq!(body["code"], "schema_incompatible", "{file}: {body}");
            assert_eq!(body["detail"]["card"], code, "{file}: {body}");
            assert_eq!(body["detail"]["issues"], issues, "{file}: {body}");
        }
    }
    assert_eq!(s.events().await.len(), events);
    let (status, _) = s.get("/api/v1/cards/demo/N2", &s.owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A type whose schemas are all defined still applies.
    let (status, body) = s
        .post_text(
            APPLY,
            &s.owner,
            Some("w2"),
            "cards: [{code: N2, title: t, fields: {type: {name: op}}}]",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // When both types list one, the card's current type's issues come first.
    sql(
        &s,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}, "op": {"schemas": ["gone"]}}}'
           WHERE name = 'type' AND plan_id IS NULL"#,
    )
    .await;
    let file = "cards: [{code: A1, fields: {type: {name: op}}}]";
    let events = s.events().await.len();
    for (url, key) in [(CHECK, None), (APPLY, Some("w3"))] {
        let (status, body) = s.post_text(url, &s.owner, key, file).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(
            body["detail"]["issues"],
            json!([{"reason": "unknown_schema", "detail": "later", "path": "/types/code/schemas/1"},
                   {"reason": "unknown_schema", "detail": "gone", "path": "/types/op/schemas/0"}]),
            "{body}"
        );
    }
    assert_eq!(s.events().await.len(), events);
}

#[tokio::test]
async fn a_file_with_another_offset_applies_again_after_its_own_apply() {
    let s = server().await;
    let (status, body) = s
        .put(
            "/api/v1/schemas/demo/extra",
            &s.owner,
            "s1",
            json!({"definition": {"properties": {
                "model": {"type": "string"},
                "at": {"type": "string", "format": "date-time"}
            }}, "ifVersion": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file = |extra: &str| {
        format!(
            "cards:
  - code: A1
    title: One
    versions: {{title: 1, extra: 1, links: 1}}
    fields:
      extra: {{at: '2026-12-31T18:00:00+08:00'}}
{extra}"
        )
    };
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w1"), &file("")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let a1 = card(&s, "A1").await;
    assert_eq!(a1["fields"]["extra"]["at"], "2026-12-31T10:00:00.000Z");
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w2"), &file("")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"]["cards"]["changed"], json!([]));
    // A refusal the core makes later (a cycle) is not turned into a conflict on the
    // time, which is as stored.
    let cycle = "      links: {items: [{to: N1, kind: start}]}
  - {code: N1, title: New, fields: {type: {name: code}, links: {items: [{to: A1, kind: start}]}}}
";
    let (status, body) = s.post_text(APPLY, &s.owner, Some("w3"), &file(cycle)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "link_cycle", "{body}");
}
