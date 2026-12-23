//! A plan's content as YAML: `GET /api/v1/plans/{project}/{plan}/export`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, WHOLE, server};
use serde_json::{Value, json};

/// p1 gains settings, a lane, a phase, a link, a plan-layer schema extension, a
/// milestone, decisions (a free one superseded by another, and one A1 recorded),
/// findings, and cards: A2 (merged into A1, archived, linked to A1 and B1, with a
/// tombstone and two numbers, one released) next to A1.
async fn detailed() -> common::Server {
    let s = server().await;
    for sql in [
        "UPDATE plan SET kicker = 'K', lede = 'L', revision = 'r2', lane_label = 'Order',
           preamble = 'pre\nline two\n', op_preamble = 'op', version = 4 WHERE id = 1",
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'a', 'First', 'n', 1)",
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES (1, 'read', 'Read', NULL, 1)",
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 1, 'One', 'https://example.com/1')",
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, 1, 'extra', '{"properties": {"model": {"type": "string", "x-indexed": true}}}', 2, 't')"#,
        r#"INSERT INTO card (id, title, fields) VALUES
             (3, 'Second "card"', '{"code": {"_v": 1, "value": "A2"}, "plan": {"_v": 2, "project_id": 1, "plan_id": 1, "lane": "a", "phase": null},
               "type": {"_v": 1, "name": "code"},
               "workflow": {"_v": 3, "state": "todo", "claim_hash": null},
               "lifecycle": {"_v": 2, "merged_into": 1, "archived_at": "2026-12-12T00:00:00.000Z"},
               "links": {"_v": 2, "items": [{"to": 1, "kind": "start"}, {"to": 2, "kind": "finish"}]},
               "extra": {"_v": 4},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES (1, 1, 'M1', 'Device test', NULL, 'a')",
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (1, 3), (1, 2)",
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, ref, card_id, reopened_at,
           superseded_by) VALUES
           (1, 1, 1, 'Old', 'b1', '2026-12-01T00:00:00.000Z', 'd-1', NULL, NULL, 3),
           (2, 1, 2, 'From A1', 'b2', '2026-12-02T00:00:00.000Z', NULL, 1, '2026-12-11T00:00:00.000Z', NULL),
           (3, 1, 3, 'New', 'b3', '2026-12-03T00:00:00.000Z', NULL, NULL, NULL, NULL)",
        "INSERT INTO finding (id, plan_id, ord, item, result, said, card_id) VALUES
           (1, 1, 1, 'Login', 'fail', 'slow', 3), (2, 1, 2, 'Logout', 'pass', NULL, NULL)",
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at, released_at) VALUES
           ('dev', 'DEV-1', 'DEV-1', 3, '2026-12-01T00:00:00.000Z', NULL),
           ('dev', 'DEV-2', 'DEV-2', 3, '2026-12-02T00:00:00.000Z', '2026-12-03T00:00:00.000Z'),
           ('dev', 'DEV-3', 'DEV-3', 2, '2026-12-02T00:00:00.000Z', NULL),
           ('adr', '7', '7', 3, '2026-12-04T00:00:00.000Z', NULL)",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

/// The export of `uri` read by `token`, parsed, after checking it is a 200 YAML answer.
async fn export(s: &common::Server, uri: &str, token: &str) -> (Value, String) {
    let (status, kind, body) = s.get_raw(uri, token).await;
    let text = String::from_utf8(body).unwrap();
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(kind.as_deref(), Some("application/yaml; charset=utf-8"));
    (serde_saphyr::from_str(&text).unwrap(), text)
}

#[tokio::test]
async fn an_export_holds_the_plans_whole_content() {
    let s = detailed().await;
    let (mut doc, text) = export(&s, "/api/v1/plans/demo/p1/export", &s.owner).await;
    assert_eq!(
        doc["plan"],
        json!({
            "project": "demo", "slug": "p1", "title": "P1", "workflows": {"default": "merge"},
            "kicker": "K", "lede": "L", "revision": "r2", "lane_label": "Order",
            "preamble": "pre\nline two\n", "op_preamble": "op",
        })
    );
    assert_eq!(
        doc["lanes"],
        json!([{"key": "a", "title": "First", "note": "n"}])
    );
    assert_eq!(
        doc["phases"],
        json!([{"key": "read", "title": "Read", "note": null}])
    );
    assert_eq!(
        doc["links"],
        json!([{"label": "One", "url": "https://example.com/1"}])
    );
    // The plan layer as stored; the project layer read-only, with its versions.
    assert_eq!(
        doc["schemas"],
        json!({"extra": {"version": 2, "body": {"properties": {"model": {"type": "string", "x-indexed": true}}}}})
    );
    assert_eq!(
        doc["project_schemas"],
        json!({
            "extra": {"version": 1, "body": {"properties": {"model": {"type": "string"}}}},
            "type": {"version": 1, "body": {"types": {"code": {"schemas": ["extra"]}, "op": {"schemas": []}}}},
        })
    );
    assert_eq!(
        doc["milestones"],
        json!([{"code": "M1", "title": "Device test", "body": null, "lane": "a", "deps": ["B1", "A2"]}])
    );
    // Decisions with no source card, by number, superseded ones by the number of the
    // one that took over; a card's decisions apart.
    assert_eq!(
        doc["decisions"],
        json!([
            {"ord": 1, "title": "Old", "body": "b1", "ref": "d-1",
             "decided_at": "2026-12-01T00:00:00.000Z", "superseded_by": 3},
            {"ord": 3, "title": "New", "body": "b3", "ref": null,
             "decided_at": "2026-12-03T00:00:00.000Z", "superseded_by": null},
        ])
    );
    assert_eq!(
        doc["card_decisions"],
        json!([
            {"ord": 2, "card": "A1", "title": "From A1", "body": "b2",
             "decided_at": "2026-12-02T00:00:00.000Z", "reopened": true, "superseded_by": null},
        ])
    );
    assert_eq!(
        doc["findings"],
        json!([
            {"ord": 1, "item": "Login", "result": "fail", "said": "slow", "card": "A2"},
            {"ord": 2, "item": "Logout", "result": "pass", "said": null, "card": null},
        ])
    );
    // Each card's versions, as a card read answers them, tombstones included.
    assert_eq!(
        doc["cards"][1]["versions"],
        json!({"title": 1, "plan": 2, "type": 1, "workflow": 3, "lifecycle": 2, "links": 2, "extra": 4})
    );
    let (_, a1) = s.get("/api/v1/cards/demo/A1", &s.owner).await;
    assert_eq!(doc["cards"][0]["versions"], a1["versions"]);
    for card in doc["cards"].as_array_mut().unwrap() {
        card.as_object_mut().unwrap().remove("versions");
    }
    // Cards by id: content without `_v`, workflow or audit, a nullable built-in
    // field (or group) the card has not as null, link and merge targets as codes, live numbers only.
    assert_eq!(
        doc["cards"],
        json!([
            {"code": "A1", "title": "A1", "fields": {
                "plan": {"project_id": 1, "plan_id": 1, "lane": null, "phase": null, "order": null},
                "type": {"name": "code"},
                "lifecycle": {"archived_at": null, "merged_into": null},
                "links": {"items": []},
                "extra": {"model": "m1"},
            }, "reserved": []},
            {"code": "A2", "title": "Second \"card\"", "fields": {
                "plan": {"project_id": 1, "plan_id": 1, "lane": "a", "phase": null, "order": null},
                "type": {"name": "code"},
                "lifecycle": {"merged_into": "A1", "archived_at": "2026-12-12T00:00:00.000Z"},
                "links": {"items": [{"to": "A1", "kind": "start"}, {"to": "B1", "kind": "finish"}]},
            }, "reserved": [
                {"namespace": "adr", "value": "7"},
                {"namespace": "dev", "value": "DEV-1"},
            ]},
        ])
    );
    // The file reads top down: the plan first, the cards last.
    let keys: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with([' ', '-']) && l.contains(':'))
        .map(|l| l.split(':').next().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "plan",
            "lanes",
            "phases",
            "links",
            "schemas",
            "project_schemas",
            "milestones",
            "decisions",
            "card_decisions",
            "findings",
            "cards",
        ]
    );
}

#[tokio::test]
async fn an_empty_plan_exports_empty_lists() {
    let s = server().await;
    let (doc, _) = export(&s, "/api/v1/plans/other/x/export", &s.owner).await;
    for key in [
        "lanes",
        "phases",
        "links",
        "milestones",
        "decisions",
        "card_decisions",
        "findings",
        "cards",
    ] {
        assert_eq!(doc[key], json!([]), "{key}");
    }
    assert_eq!(doc["schemas"], json!({}));
    assert_eq!(doc["project_schemas"], json!({}));
}

#[tokio::test]
async fn an_export_follows_the_read_scope() {
    let s = detailed().await;
    // A session bound to p1 reads it; a card of p2 it cannot read shows hidden, as in
    // card reads.
    let (doc, _) = export(&s, "/api/v1/plans/demo/p1/export", SESSION).await;
    assert_eq!(
        doc["cards"][1]["fields"]["links"]["items"],
        json!([{"to": "A1", "kind": "start"}, {"hidden": true, "kind": "finish"}])
    );
    assert_eq!(
        doc["milestones"][0]["deps"],
        json!([{"hidden": true}, "A2"])
    );
    let (status, body) = s.get("/api/v1/plans/demo/p2/export", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "out_of_scope");
    // A session bound to the whole project reads every plan of it.
    s.whole_project_session().await;
    let (doc, _) = export(&s, "/api/v1/plans/demo/p2/export", WHOLE).await;
    assert_eq!(doc["cards"][0]["code"], "B1");
    // Missing plans and projects answer as plan reads do.
    for uri in [
        "/api/v1/plans/demo/nope/export",
        "/api/v1/plans/nope/p1/export",
    ] {
        let (status, body) = s.get(uri, &s.owner).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        assert_eq!(body["code"], "not_found");
    }
    let (status, body) = s.get("/api/v1/plans/other/x/export", SESSION).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = s.get("/api/v1/plans/demo/p1/export?full=1", &s.owner).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["detail"]["path"], "?full");
}

#[tokio::test]
async fn exported_texts_and_values_read_back_as_stored() {
    let s = server().await;
    let texts = [
        "1",
        "true",
        "null",
        "007",
        "- x",
        "a: b",
        "# x",
        " lead",
        "~",
        "yes",
        "on",
        "2026-12-12",
        "0x1F",
        ".inf",
        "",
        // Long lines with runs of spaces, which a folding writer could rewrap.
        &format!("{}  two  spaces {}", "word ".repeat(20), "end ".repeat(20)),
        // Multi-line text with indented first lines and blank lines at either end.
        "  indented first\nsecond\n",
        "\n\nafter blanks\n\n\n",
        "tab\tand trailing space \nline",
        "crlf\r\nline",
    ];
    sqlx::query("UPDATE plan SET kicker = ?, lede = ? WHERE id = 3")
        .bind(texts[9])
        .bind(texts[16])
        .execute(s.store.pool())
        .await
        .unwrap();
    for (i, text) in texts.iter().enumerate() {
        let fields = json!({
            "code": {"_v": 1, "value": format!("V{i}")},
            "plan": {"_v": 1, "project_id": 2, "plan_id": 3, "order": 1.5},
            "type": {"_v": 1, "name": "code"}, "workflow": {"_v": 1, "state": "todo"},
            "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
            "extra": {"_v": 1, "model": text, "n": 1, "f": 1.0, "b": false, "s": "1",
                      "list": ["2", 2, null], "big": u64::MAX},
            "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
        });
        sqlx::query("INSERT INTO card (id, title, fields) VALUES (?, ?, ?)")
            .bind(200 + i as i64)
            .bind(*text)
            .bind(fields.to_string())
            .execute(s.store.pool())
            .await
            .unwrap();
    }
    let (doc, _) = export(&s, "/api/v1/plans/other/x/export", &s.owner).await;
    assert_eq!(doc["plan"]["kicker"], texts[9]);
    assert_eq!(doc["plan"]["lede"], texts[16]);
    let cards = doc["cards"].as_array().unwrap();
    assert_eq!(cards.len(), texts.len());
    for (card, text) in cards.iter().zip(texts) {
        assert_eq!(card["title"], text);
        assert_eq!(
            card["fields"]["extra"],
            json!({"model": text, "n": 1, "f": 1.0, "b": false, "s": "1",
                   "list": ["2", 2, null], "big": u64::MAX})
        );
        assert!(card["fields"]["extra"]["f"].is_f64());
        assert_eq!(card["fields"]["plan"]["order"], 1.5);
    }
}

#[tokio::test]
async fn bad_stored_cards_export_as_card_reads_show_them() {
    let s = server().await;
    let card = |links: &str, lifecycle: &str| {
        format!(
            r#"{{"plan": {{"_v": 1, "project_id": 2, "plan_id": 3}},
                "type": {{"_v": 1, "name": "code"}}, "workflow": {{"_v": 1, "state": "todo"}},
                "links": {links}, "lifecycle": {lifecycle},
                "audit": {{"updated_at": "2026-12-10T08:00:00.000Z"}}}}"#
        )
    };
    for (id, code, fields) in [
        (
            5,
            "X1",
            card(
                r#"{"_v": 1, "items": [{"to": 99, "kind": "start"}]}"#,
                r#"{"_v": 1}"#,
            ),
        ),
        (
            6,
            "X2",
            card(
                r#"{"_v": 1, "items": []}"#,
                r#"{"_v": 1, "merged_into": 99}"#,
            ),
        ),
        (
            7,
            "X3",
            card(r#"{"_v": 1, "items": []}"#, "{}").replace(r#", "lifecycle": {}"#, ""),
        ),
    ] {
        sqlx::query("INSERT INTO card (id, title, fields) VALUES (?, ?, ?)")
            .bind(id)
            .bind(code)
            .bind(fields.replacen(
                '{',
                &format!(r#"{{"code": {{"_v": 1, "value": "{code}"}}, "#),
                1,
            ))
            .execute(s.store.pool())
            .await
            .unwrap();
    }
    let (doc, _) = export(&s, "/api/v1/plans/other/x/export", &s.owner).await;
    // A link or merge to no card of the project shows as null, as in card reads.
    let (_, listed) = s.get("/api/v1/plans/other/x/cards", &s.owner).await;
    let cards = doc["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 3);
    for (exported, read) in cards.iter().zip(listed["cards"].as_array().unwrap()) {
        assert_eq!(exported["fields"]["links"], read["fields"]["links"]);
    }
    assert_eq!(
        cards[0]["fields"]["links"]["items"],
        json!([{"to": null, "kind": "start"}])
    );
    assert_eq!(cards[1]["fields"]["lifecycle"]["merged_into"], Value::Null);
    // A card stored without a lifecycle exports it as nulls.
    assert_eq!(
        cards[2]["fields"]["lifecycle"],
        json!({"archived_at": null, "merged_into": null})
    );
}
