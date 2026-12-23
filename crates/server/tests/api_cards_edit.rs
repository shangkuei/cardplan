//! Editing cards: `PATCH /api/v1/cards/{project}/{code}`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, server};
use serde_json::{Value, json};

const A1: &str = "/api/v1/cards/demo/A1";

/// The fixture plus lane `l1` in p1, `extra.model` x-indexed, cards A2 (p1, type `op`)
/// and Z1 (p1, archived), and type `noted` applying `note` (with `text` required).
async fn setup() -> Server {
    let s = server().await;
    for sql in [
        "INSERT INTO lane (plan_id, key, title, ord) VALUES (1, 'l1', 'L1', 1)",
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-indexed": true}}}'
           WHERE name = 'extra'"#,
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"]}, "op": {"schemas": []},
             "noted": {"schemas": ["note"]}}}' WHERE name = 'type'"#,
        r#"INSERT INTO schema_def (project_id, plan_id, name, body, version, updated_at) VALUES
             (1, NULL, 'note', '{"properties": {"text": {"type": "string"}}, "required": ["text"]}', 1, 't')"#,
        r#"INSERT INTO card (id, title, fields) VALUES
             (6, 'A2', '{"code": {"_v": 1, "value": "A2"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 1}, "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}'),
             (7, 'Z1', '{"code": {"_v": 1, "value": "Z1"}, "plan": {"_v": 1, "project_id": 1, "plan_id": 1},
               "type": {"_v": 1, "name": "op"}, "workflow": {"_v": 1, "state": "todo"},
               "lifecycle": {"_v": 2, "archived_at": "2026-12-10T09:00:00.000Z"},
               "links": {"_v": 1, "items": []},
               "audit": {"updated_at": "2026-12-10T08:00:00.000Z"}}')"#,
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    s
}

async fn patch(s: &Server, uri: &str, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("PATCH", uri, Some(token), Some(key), Some(body))
        .await
}

async fn event_count(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_owner_edits_title_data_plan_and_links() {
    let s = setup().await;
    let body = json!({
        "title": " Renamed ",
        "fields": {
            "extra": {"model": "m2"},
            "plan": {"lane": "l1"},
            "links": {"items": [{"to": "A2", "kind": "start"}, {"to": "B1", "kind": "finish"}]}
        },
        "ifVersion": {"title": 1, "extra": 1, "plan": 1, "links": 1}
    });
    let (status, answer) = patch(&s, A1, &s.owner, "e1", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["versions"],
        json!({"title": 2, "plan": 2, "type": 1, "workflow": 1, "lifecycle": 1, "links": 2, "extra": 2})
    );
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["title"], "Renamed");
    assert_eq!(card["code"], "A1");
    assert!(card["fields"].get("code").is_none(), "{card}");
    assert!(card["versions"].get("code").is_none(), "{card}");
    assert_eq!(card["fields"]["extra"], json!({"model": "m2"}));
    assert_eq!(card["fields"]["plan"]["lane"], "l1");
    assert_eq!(
        card["fields"]["links"]["items"],
        json!([{"to": "A2", "kind": "start"}, {"to": "B1", "kind": "finish"}])
    );
    let index = s.index(1).await;
    assert!(
        index.contains(&("extra.model".into(), "m2".into())),
        "{index:?}"
    );
    assert!(
        index.contains(&("links.start".into(), "6".into())),
        "{index:?}"
    );
    let payload = s.payloads().await.pop().unwrap();
    assert_eq!(
        payload,
        json!({"op": "edit", "links": {
        "added": [{"to": 6, "kind": "start"}, {"to": 2, "kind": "finish"}], "removed": []},
        "changes": [
            {"path": "title", "from": "A1", "to": "Renamed"},
            {"path": "extra.model", "from": "m1", "to": "m2"},
            {"path": "plan.lane", "from": null, "to": "l1"}
        ]})
    );

    // The same write id replays; a write that changes nothing writes no event.
    let events = event_count(&s).await;
    assert_eq!(
        patch(&s, A1, &s.owner, "e1", body).await,
        (StatusCode::OK, answer.clone())
    );
    let same = json!({"fields": {"extra": {"model": "m2"}}, "ifVersion": {"extra": 2}});
    let (status, again) = patch(&s, A1, &s.owner, "e2", same).await;
    assert_eq!((status, &again), (StatusCode::OK, &answer));
    assert_eq!(event_count(&s).await, events);
}

#[tokio::test]
async fn versions_are_required_and_checked() {
    let s = setup().await;
    let (status, answer) = patch(&s, A1, &s.owner, "v1", json!({"title": "T"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["code"], "if_version_missing");
    let null = json!({"title": "T", "ifVersion": null});
    let (status, answer) = patch(&s, A1, &s.owner, "v0", null).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("if_version_missing"))
    );
    assert_eq!(answer["detail"], json!({"keys": ["title"]}));
    let body = json!({"fields": {"extra": {"model": "x"}}, "ifVersion": {"extra": 5}});
    let (status, answer) = patch(&s, A1, &s.owner, "v2", body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["code"], "version_conflict");
    assert_eq!(
        answer["detail"]["mismatches"],
        json!([{"key": "extra", "expected": 5, "actual": 1}])
    );
}

#[tokio::test]
async fn only_the_owner_edits_and_with_a_write_id() {
    let s = setup().await;
    let body = json!({"title": "T", "ifVersion": {"title": 1}});
    let (status, _) = s
        .send("PATCH", A1, Some(&s.owner), None, Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for body in [body, json!([])] {
        let (status, answer) = patch(&s, A1, SESSION, "s1", body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    }
    let (status, _) = patch(&s, "/api/v1/cards/demo/NOPE", &s.owner, "n", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_edits_are_refused_at_their_path() {
    let s = setup().await;
    let v = |key: &str| json!({ key: 1 });
    for (fields, if_version, code, path) in [
        (
            json!({"code": {"value": "A9"}}),
            json!({}),
            "field_invalid",
            "/fields/code",
        ),
        (
            json!({"workflow": {"state": "doing"}}),
            v("workflow"),
            "field_invalid",
            "/fields/workflow",
        ),
        (
            json!({"lifecycle": {"archived_at": "x"}}),
            v("lifecycle"),
            "field_invalid",
            "/fields/lifecycle/archived_at",
        ),
        (
            json!({"plan": {"lane": "l9"}}),
            v("plan"),
            "field_invalid",
            "/fields/plan/lane",
        ),
        (
            json!({"extra": {"model": 1}}),
            v("extra"),
            "field_invalid",
            "/fields/extra/model",
        ),
        (
            json!({"note": {"text": "t"}}),
            v("note"),
            "field_invalid",
            "/fields/note",
        ),
        (
            json!({"links": {"items": [{"to": "NOPE", "kind": "start"}]}}),
            v("links"),
            "field_invalid",
            "/fields/links/items/0/to",
        ),
        (
            json!({"links": {"items": [{"to": 6, "kind": "start"}]}}),
            v("links"),
            "field_invalid",
            "/fields/links/items/0/to",
        ),
        (
            json!({"type": {"name": "op"}}),
            v("type"),
            "field_invalid",
            "/fields/extra",
        ),
    ] {
        let body = json!({"fields": fields, "ifVersion": if_version});
        let (status, answer) = patch(&s, A1, &s.owner, "b", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        assert_eq!(answer["code"], code, "{body}: {answer}");
        assert_eq!(answer["detail"]["path"], path, "{body}: {answer}");
    }
    for (fields, if_version, code, path) in [
        (
            json!({"plan": null}),
            v("plan"),
            "field_invalid",
            "/fields/plan",
        ),
        (
            json!({"plan": {"project_id": 2}}),
            v("plan"),
            "field_invalid",
            "/fields/plan/project_id",
        ),
        (
            json!({"links": {"items": [{"to": "A1", "kind": "start"}]}}),
            v("links"),
            "field_invalid",
            "/fields/links/items/0/to",
        ),
    ] {
        let body = json!({"fields": fields, "ifVersion": if_version});
        let (status, answer) = patch(&s, A1, &s.owner, "b2", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        assert_eq!(
            (answer["code"].as_str(), answer["detail"]["path"].as_str()),
            (Some(code), Some(path)),
            "{body}"
        );
    }
    let twice = json!({"fields": {"links": {"items": [{"to": "A2", "kind": "start"}, {"to": "A2", "kind": "start"}]}},
                       "ifVersion": {"links": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "d", twice).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::CONFLICT, Some("conflict")),
        "{answer}"
    );
    let unknown = json!({"title": "T", "ifVersion": {"title": 1, "nope": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "u", unknown).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("if_version_unknown")),
        "{answer}"
    );
    let (status, answer) = patch(
        &s,
        A1,
        &s.owner,
        "t",
        json!({"title": " ", "ifVersion": {"title": 1}}),
    )
    .await;
    assert_eq!(
        (status, answer["detail"]["path"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("/title"))
    );
}

#[tokio::test]
async fn link_rules_name_the_cards_by_code() {
    let s = setup().await;
    let links = |to: &str| {
        json!({"fields": {"links": {"items": [{"to": to, "kind": "start"}]}},
                                  "ifVersion": {"links": 1}})
    };
    let (status, answer) = patch(&s, A1, &s.owner, "l1", links("Z1")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "card_archived");
    assert_eq!(answer["detail"]["cards"][0]["ref"], "demo/Z1");

    let (status, answer) = patch(&s, "/api/v1/cards/demo/A2", &s.owner, "l2", links("A1")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = patch(&s, A1, &s.owner, "l3", links("A2")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "link_cycle");
    assert_eq!(
        answer["detail"]["path"],
        json!(["demo/A1", "demo/A2", "demo/A1"])
    );

    // A longer way round names every card on it: A2 -> B1 -> A1.
    let to = |code: &str, v: u64| json!({"fields": {"links": {"items": [{"to": code, "kind": "start"}]}}, "ifVersion": {"links": v}});
    let (status, answer) = patch(&s, "/api/v1/cards/demo/A2", &s.owner, "l4", to("B1", 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = patch(&s, "/api/v1/cards/demo/B1", &s.owner, "l5", to("A1", 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = patch(&s, A1, &s.owner, "l6", links("A2")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(
        answer["detail"]["path"],
        json!(["demo/A1", "demo/A2", "demo/B1", "demo/A1"])
    );
}

#[tokio::test]
async fn a_type_change_clears_old_data_and_is_locked_once_started() {
    let s = setup().await;
    let body = json!({
        "fields": {"type": {"name": "noted"}, "extra": null, "note": {"text": "t"}},
        "ifVersion": {"type": 1, "extra": 1, "note": 0}
    });
    let (status, answer) = patch(&s, A1, &s.owner, "t1", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["note"], json!({"text": "t"}));
    assert!(card["fields"].get("extra").is_none(), "{card}");
    assert!(s.index(1).await.iter().all(|(p, _)| p != "extra.model"));

    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'doing') WHERE id = 6",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let body = json!({"fields": {"type": {"name": "code"}}, "ifVersion": {"type": 1}});
    let (status, answer) = patch(&s, "/api/v1/cards/demo/A2", &s.owner, "t2", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "type_locked");
}

#[tokio::test]
async fn an_archived_plan_takes_no_edits() {
    let s = setup().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = patch(
        &s,
        A1,
        &s.owner,
        "a",
        json!({"title": "T", "ifVersion": {"title": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "plan_archived");
}

#[tokio::test]
async fn a_session_in_an_archived_plan_is_refused_as_a_session() {
    let s = setup().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let body = json!({"title": "T", "ifVersion": {"title": 1}});
    let (status, answer) = patch(&s, A1, SESSION, "a", body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
}

#[tokio::test]
async fn the_event_names_only_the_changed_keys() {
    let s = setup().await;
    let body = json!({"fields": {"extra": {"model": "m2"}, "plan": {"lane": null}},
                      "ifVersion": {"extra": 1, "plan": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "e", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let versions: String =
        sqlx::query_scalar("SELECT versions FROM event ORDER BY id DESC LIMIT 1")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&versions).unwrap(),
        json!({"extra": 2})
    );
}

#[tokio::test]
async fn a_card_with_a_decision_keeps_its_type() {
    let s = setup().await;
    sqlx::query(
        "INSERT INTO decision (plan_id, ord, title, body, card_id) VALUES (1, 1, 'D', 'b', 6)",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let body = json!({"fields": {"type": {"name": "code"}}, "ifVersion": {"type": 1}});
    let (status, answer) = patch(&s, "/api/v1/cards/demo/A2", &s.owner, "d", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "type_locked");
}

#[tokio::test]
async fn a_type_change_keeps_finish_links_into_the_card_valid() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra"], "finish_targets": ["op"]},
             "op": {"schemas": []}, "noted": {"schemas": ["note"]}}}' WHERE name = 'type'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let body = json!({"fields": {"links": {"items": [{"to": "A2", "kind": "finish"}]}},
                      "ifVersion": {"links": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "f1", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let body = json!({"fields": {"type": {"name": "noted"}, "note": {"text": "t"}},
                      "ifVersion": {"type": 1, "note": 0}});
    let (status, answer) = patch(&s, "/api/v1/cards/demo/A2", &s.owner, "f2", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "link_target_invalid");
}

#[tokio::test]
async fn bad_data_on_a_card_further_along_does_not_fail_a_links_edit() {
    let s = setup().await;
    // A2 starts B1, and B1 sits in a state the workflow does not know.
    for sql in [
        r#"UPDATE card SET fields = json_set(fields, '$.links.items', json('[{"to": 2, "kind": "start"}]'))
           WHERE id = 6"#,
        "INSERT INTO card_index (card_id, path, value) VALUES (6, 'links.start', '2')",
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'nope') WHERE id = 2",
    ] {
        sqlx::query(sql).execute(s.store.pool()).await.unwrap();
    }
    let body = json!({"fields": {"links": {"items": [{"to": "A2", "kind": "start"}]}},
                      "ifVersion": {"links": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "b", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_null_title_is_refused_and_a_reorder_writes_no_links_payload() {
    let s = setup().await;
    let (status, answer) = patch(
        &s,
        A1,
        &s.owner,
        "n",
        json!({"title": null, "ifVersion": {"title": 1}}),
    )
    .await;
    assert_eq!(
        (status, answer["detail"]["path"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("/title"))
    );

    let links = |items: Value, v: u64| json!({"fields": {"links": {"items": items}}, "ifVersion": {"links": v}});
    let both = json!([{"to": "A2", "kind": "start"}, {"to": "B1", "kind": "start"}]);
    let (status, answer) = patch(&s, A1, &s.owner, "r1", links(both, 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let swapped = json!([{"to": "B1", "kind": "start"}, {"to": "A2", "kind": "start"}]);
    let (status, answer) = patch(&s, A1, &s.owner, "r2", links(swapped, 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(s.payloads().await.pop().unwrap(), json!({"op": "edit"}));
}

/// The `changes` of the last event.
async fn last_changes(s: &Server) -> Value {
    s.payloads().await.pop().unwrap()["changes"].take()
}

#[tokio::test]
async fn an_edit_records_only_the_fields_it_changes() {
    let s = setup().await;
    // `model` is sent as stored; `size` is new.
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string"},
             "size": {"type": "integer"}, "tags": {"type": "array", "items": {"type": "string"}}}}'
           WHERE name = 'extra'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let body = json!({"title": "A1", "fields": {"extra": {"model": "m1", "size": 3, "tags": ["x"]}},
                      "ifVersion": {"title": 1, "extra": 1}});
    let (status, answer) = patch(&s, A1, &s.owner, "c1", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([
            {"path": "extra.size", "from": null, "to": 3},
            {"path": "extra.tags", "from": null, "to": ["x"]}
        ])
    );
    // A field left out of a data schema goes, since the schema is replaced whole.
    let body = json!({"fields": {"extra": {"size": 4, "tags": ["x"]}}, "ifVersion": {"extra": 2}});
    let (status, answer) = patch(&s, A1, &s.owner, "c2", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([
            {"path": "extra.model", "from": "m1", "to": null},
            {"path": "extra.size", "from": 3, "to": 4}
        ])
    );
    // Cleared, then written again over what is left of it.
    let body = json!({"fields": {"extra": null}, "ifVersion": {"extra": 3}});
    let (status, answer) = patch(&s, A1, &s.owner, "c3", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([
            {"path": "extra.size", "from": 4, "to": null},
            {"path": "extra.tags", "from": ["x"], "to": null}
        ])
    );
    let body = json!({"fields": {"extra": {"model": "m3"}}, "ifVersion": {"extra": 4}});
    let (status, answer) = patch(&s, A1, &s.owner, "c4", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([{"path": "extra.model", "from": null, "to": "m3"}])
    );
}

#[tokio::test]
async fn a_type_change_records_the_type_and_the_data_it_drops() {
    let s = setup().await;
    let body = json!({"fields": {"type": {"name": "noted"}, "extra": null, "note": {"text": "t"}},
                      "ifVersion": {"type": 1, "extra": 1, "note": 0}});
    let (status, answer) = patch(&s, A1, &s.owner, "t1", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([
            {"path": "extra.model", "from": "m1", "to": null},
            {"path": "note.text", "from": null, "to": "t"},
            {"path": "type.name", "from": "code", "to": "noted"}
        ])
    );
}

#[tokio::test]
async fn a_long_text_is_recorded_as_its_length_and_hash() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string"},
             "tags": {"type": "array", "items": {"type": "string"}}}}' WHERE name = 'extra'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let write = async |key: &str, text: &str, v: u64| {
        let body = json!({"fields": {"extra": {"model": text}}, "ifVersion": {"extra": v}});
        let (status, answer) = patch(&s, A1, &s.owner, key, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        last_changes(&s).await
    };
    // Characters are counted, not bytes: 200 of them stay as written.
    let fits = "字".repeat(200);
    assert_eq!(
        write("l1", &fits, 1).await,
        json!([{"path": "extra.model", "from": "m1", "to": fits}])
    );
    let long = "a".repeat(201);
    let short_form = json!({"chars": 201,
        "sha256": "a92efd82109373e58f9a2056dee01e807e216ce6075f7051207c0a9f7d666e50"});
    assert_eq!(
        write("l2", &long, 2).await,
        json!([{"path": "extra.model", "from": fits, "to": short_form}])
    );
    assert_eq!(
        write("l3", "m1", 3).await,
        json!([{"path": "extra.model", "from": short_form, "to": "m1"}])
    );
    // In a list, each long item on its own.
    let body = json!({"fields": {"extra": {"model": "m1", "tags": ["x", long]}},
                      "ifVersion": {"extra": 4}});
    let (status, answer) = patch(&s, A1, &s.owner, "l4", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        last_changes(&s).await,
        json!([{"path": "extra.tags", "from": null, "to": ["x", short_form]}])
    );
}

#[tokio::test]
async fn a_merge_that_clears_a_claim_does_not_record_the_workflow() {
    let s = setup().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'doing',
           '$.workflow.claim_hash', 'secret-hash') WHERE id = 1",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let mut body = merge(json!("A2"), 1);
    body["force"] = json!(true);
    let (status, answer) = patch(&s, A1, &s.owner, "u1", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "edit", "merged_into": {"from": null, "to": 6}})
    );
}

fn merge(to: Value, v: u64) -> Value {
    json!({"fields": {"lifecycle": {"merged_into": to}}, "ifVersion": {"lifecycle": v}})
}

#[tokio::test]
async fn a_card_merges_by_code_and_unmerges() {
    let s = setup().await;
    let (status, answer) = patch(&s, A1, &s.owner, "m1", merge(json!("A2"), 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["lifecycle"]["merged_into"], "A2");
    assert!(
        s.index(1)
            .await
            .contains(&("lifecycle.merged_into".into(), "6".into()))
    );
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "edit", "merged_into": {"from": null, "to": 6}})
    );

    let (status, answer) = patch(&s, A1, &s.owner, "m2", merge(Value::Null, 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, card) = s.get(A1, &s.owner).await;
    assert!(
        card["fields"]["lifecycle"].get("merged_into").is_none(),
        "{card}"
    );
    assert!(
        s.index(1)
            .await
            .iter()
            .all(|(p, _)| p != "lifecycle.merged_into")
    );
    assert_eq!(
        s.payloads().await.pop().unwrap(),
        json!({"op": "edit", "merged_into": {"from": 6, "to": null}})
    );
}

#[tokio::test]
async fn merge_targets_are_checked() {
    let s = setup().await;
    let at = |answer: &Value| answer["detail"]["path"].as_str().map(str::to_owned);
    for (to, key) in [(json!("NOPE"), "t1"), (json!("A1"), "t2"), (json!(6), "t3")] {
        let (status, answer) = patch(&s, A1, &s.owner, key, merge(to, 1)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(
            at(&answer).as_deref(),
            Some("/fields/lifecycle/merged_into")
        );
    }
    let (status, answer) = patch(&s, A1, &s.owner, "t4", merge(json!("Z1"), 1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("card_archived"))
    );

    // A2 merges into A1; A1 into A2 would close a loop.
    let a2 = "/api/v1/cards/demo/A2";
    let (status, answer) = patch(&s, a2, &s.owner, "t5", merge(json!("A1"), 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = patch(&s, A1, &s.owner, "t6", merge(json!("A2"), 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(
        at(&answer).as_deref(),
        Some("/fields/lifecycle/merged_into")
    );
}

#[tokio::test]
async fn merging_an_active_card_needs_force() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE card SET fields = json_set(fields, '$.workflow', json('{"_v": 3, "state": "doing", "claim_hash": "h", "claimed_at": "t"}'))
           WHERE id = 1"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = patch(&s, A1, &s.owner, "f1", merge(json!("A2"), 1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("card_active"))
    );
    let mut body = merge(json!("A2"), 1);
    body["force"] = json!(true);
    let (status, answer) = patch(&s, A1, &s.owner, "f2", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["workflow"], 4);
    let flags: Option<String> =
        sqlx::query_scalar("SELECT flags FROM event ORDER BY id DESC LIMIT 1")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(flags.as_deref(), Some(r#"{"force":true}"#));
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "doing");
    assert!(
        card["fields"]["workflow"].get("claimed_at").is_none(),
        "{card}"
    );

    // Unmerging it returns it to the start.
    let (status, answer) = patch(&s, A1, &s.owner, "f3", merge(Value::Null, 2)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["versions"]["workflow"], 5);
    let (_, card) = s.get(A1, &s.owner).await;
    assert_eq!(card["fields"]["workflow"]["state"], "todo");
    let (from, to): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT from_state, to_state FROM event ORDER BY id DESC LIMIT 1")
            .fetch_one(s.store.pool())
            .await
            .unwrap();
    assert_eq!(
        (from.as_deref(), to.as_deref()),
        (Some("doing"), Some("todo"))
    );

    let mut body = merge(json!("A2"), 3);
    body["force"] = json!(null);
    let (status, answer) = patch(&s, A1, &s.owner, "f4", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["path"], "/force");
}

#[tokio::test]
async fn a_merge_target_with_bad_data_takes_the_merge() {
    let s = setup().await;
    sqlx::query(
        "UPDATE card SET fields = json_set(fields, '$.workflow.state', 'nope') WHERE id = 2",
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let (status, answer) = patch(&s, A1, &s.owner, "b", merge(json!("B1"), 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_merge_into_an_archived_plan_is_refused() {
    let s = setup().await;
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 2")
        .execute(s.store.pool())
        .await
        .unwrap();
    let (status, answer) = patch(&s, A1, &s.owner, "p", merge(json!("B1"), 1)).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("plan_archived")),
        "{answer}"
    );
}

#[tokio::test]
async fn a_workflow_version_sent_with_a_merge_is_checked() {
    let s = setup().await;
    let mut body = merge(json!("A2"), 1);
    body["ifVersion"]["workflow"] = json!(9);
    let (status, answer) = patch(&s, A1, &s.owner, "w1", body.clone()).await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::CONFLICT, Some("version_conflict")),
        "{answer}"
    );
    body["ifVersion"]["workflow"] = json!(1);
    let (status, answer) = patch(&s, A1, &s.owner, "w2", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_refuses_edits() {
    let s = setup().await;
    // A1 gets a link and is merged, so that removal and unmerge are writes it can take.
    let links = "/api/v1/cards/demo/A1/links";
    let link = json!({"to": "A2", "kind": "start", "ifVersion": {"links": 1}});
    let (status, answer) = s
        .send("POST", links, Some(&s.owner), Some("l"), Some(link))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (status, answer) = patch(&s, A1, &s.owner, "m", merge(json!("A2"), 1)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}, "op": {"schemas": []},
             "noted": {"schemas": ["note"]}}}' WHERE name = 'type'"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let events = event_count(&s).await;
    let a2 = "/api/v1/cards/demo/A2";
    let unknown = json!([{"reason": "unknown_schema", "detail": "later",
                          "path": "/types/code/schemas/1"}]);
    // The card's own type, the type it changes to, and every edit-path write.
    for (method, uri, key, body) in [
        (
            "PATCH",
            A1,
            "u1",
            json!({"title": "T", "ifVersion": {"title": 1}}),
        ),
        (
            "PATCH",
            A1,
            "u2",
            json!({"fields": {"later": {"x": 1}}, "ifVersion": {"later": 1}}),
        ),
        (
            "PATCH",
            A1,
            "u3",
            json!({"fields": {"type": {"name": "op"}}, "ifVersion": {"type": 1}}),
        ),
        (
            "PATCH",
            a2,
            "u4",
            json!({"fields": {"type": {"name": "code"}}, "ifVersion": {"type": 1}}),
        ),
        ("PATCH", A1, "u5", merge(json!(null), 2)),
        (
            "POST",
            links,
            "u8",
            json!({"to": "B1", "kind": "start", "ifVersion": {"links": 2}}),
        ),
        (
            "DELETE",
            links,
            "u9",
            json!({"to": "A2", "kind": "start", "ifVersion": {"links": 2}}),
        ),
    ] {
        let (status, answer) = s
            .send(method, uri, Some(&s.owner), Some(key), Some(body))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {answer}");
        assert_eq!(answer["code"], "schema_incompatible", "{key}: {answer}");
        assert_eq!(answer["detail"]["issues"], unknown, "{key}");
    }
    assert_eq!(event_count(&s).await, events);
    // A card whose type lists only defined schemas still takes edits.
    let body = json!({"title": "T", "ifVersion": {"title": 1}});
    let (status, answer) = patch(&s, a2, &s.owner, "u7", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}
