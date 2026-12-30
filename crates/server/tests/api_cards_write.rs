//! Adding cards: `POST /api/v1/plans/{project}/{plan}/cards`.

mod common;

use axum::http::StatusCode;
use common::{SESSION, Server, WHOLE, server};
use serde_json::{Value, json};

const CARDS: &str = "/api/v1/plans/demo/p1/cards";

/// The fixture plus lane `l1` in p1, `extra.model` x-indexed, and an archived card Z1.
async fn setup() -> Server {
    let s = server().await;
    for sql in [
        "INSERT INTO lane (plan_id, key, title, ord) VALUES (1, 'l1', 'L1', 1)",
        "INSERT INTO phase (plan_id, key, title, ord) VALUES (1, 'f1', 'F1', 1)",
        r#"UPDATE schema_def SET body = '{"properties": {"model": {"type": "string", "x-indexed": true}}}'
           WHERE name = 'extra'"#,
        r#"INSERT INTO card (id, title, fields) VALUES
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

async fn post(s: &Server, token: &str, key: &str, body: Value) -> (StatusCode, Value) {
    s.send("POST", CARDS, Some(token), Some(key), Some(body))
        .await
}

async fn card_count(s: &Server) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM card")
        .fetch_one(s.store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_owner_adds_a_card_in_the_initial_state() {
    let s = setup().await;
    let body = json!({
        "code": "N1",
        "title": " New card ",
        "fields": {
            "type": {"name": "code"},
            "plan": {"lane": "l1", "phase": "f1"},
            "links": {"items": [{"to": "A1", "kind": "start"}, {"to": "B1", "kind": "finish"}]},
            "extra": {"model": "m9"}
        }
    });
    let (status, answer) = post(&s, &s.owner, "c1", body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let versions = json!({"title": 1, "plan": 1, "type": 1, "workflow": 1, "lifecycle": 1,
                          "links": 1, "extra": 1});
    assert_eq!(answer, json!({"code": "N1", "versions": versions}));

    let (status, card) = s.get("/api/v1/cards/demo/N1", &s.owner).await;
    assert_eq!(status, StatusCode::OK, "{card}");
    assert_eq!(card["title"], "New card");
    let fields = &card["fields"];
    assert_eq!(
        fields["workflow"],
        json!({"state": "todo", "claimed": false})
    );
    assert_eq!(fields["lifecycle"], json!({}));
    assert_eq!(
        fields["plan"],
        json!({"project_id": 1, "plan_id": 1, "lane": "l1", "phase": "f1"})
    );
    assert_eq!(
        fields["links"],
        json!({"items": [{"to": "A1", "kind": "start"}, {"to": "B1", "kind": "finish"}]})
    );
    assert_eq!(fields["extra"], json!({"model": "m9"}));
    assert_eq!(card["versions"], versions);

    let id = card["id"].as_i64().unwrap();
    let index = s.index(id).await;
    assert!(
        index.contains(&("extra.model".into(), "m9".into())),
        "{index:?}"
    );
    assert!(
        index.contains(&("plan.lane".into(), "l1".into())),
        "{index:?}"
    );
    assert!(
        index.contains(&("links.start".into(), "1".into())),
        "{index:?}"
    );
    let (_, listed) = s.get(&format!("{CARDS}?f.links.finish=B1"), &s.owner).await;
    assert_eq!(listed["cards"][0]["code"], "N1", "{listed}");
    assert_eq!(listed["cards"][0]["waits_on"], json!(["A1"]), "{listed}");

    let events = s.events().await;
    assert_eq!(events.last(), Some(&("content".into(), Some(1), Some(1))));
    assert_eq!(s.payloads().await.last(), Some(&json!({"op": "create"})));

    // The same write id answers the same, and adds nothing.
    let count = card_count(&s).await;
    assert_eq!(
        post(&s, &s.owner, "c1", body).await,
        (StatusCode::CREATED, answer)
    );
    assert_eq!(card_count(&s).await, count);
}

#[tokio::test]
async fn a_bare_card_gets_empty_links_and_no_data() {
    let s = setup().await;
    let body = json!({"code": "N2", "title": "Bare", "fields": {"type": {"name": "op"}}});
    let (status, answer) = post(&s, &s.owner, "c2", body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    // `fields: null` is no fields: the type is then missing.
    let body = json!({"code": "N9", "title": "T", "fields": null});
    let (status, answer) = post(&s, &s.owner, "c9", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["detail"]["path"], "/fields/type/name", "{answer}");
    let (_, card) = s.get("/api/v1/cards/demo/N2", &s.owner).await;
    assert_eq!(card["fields"]["links"], json!({"items": []}));
    assert!(card["fields"].get("extra").is_none(), "{card}");
}

#[tokio::test]
async fn writes_need_a_write_id_and_the_owner() {
    let s = setup().await;
    let body = json!({"code": "N3", "title": "T", "fields": {"type": {"name": "op"}}});
    let (status, answer) = s
        .send("POST", CARDS, Some(&s.owner), None, Some(body.clone()))
        .await;
    assert_eq!(
        (status, answer["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("write_id_missing")),
        "{answer}"
    );
    // A session learns nothing from the body, not even whether a link target exists.
    let mut linked = body.clone();
    linked["fields"]["links"] = json!({"items": [{"to": "NOPE", "kind": "start"}]});
    for body in [body, linked, json!([]), json!({"code": 1})] {
        let (status, answer) = post(&s, SESSION, "s1", body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(answer["code"], "out_of_scope");
    }
    assert!(s.get("/api/v1/cards/demo/N3", &s.owner).await.0 == StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_whole_project_session_is_out_of_scope_too() {
    let s = setup().await;
    s.whole_project_session().await;
    let body = json!({"code": "N7", "title": "T", "fields": {"type": {"name": "op"}}});
    let (status, answer) = s
        .send("POST", CARDS, Some(WHOLE), Some("w"), Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    // It reads every plan, but it is refused before the plan is looked up.
    let (status, answer) = s
        .send(
            "POST",
            "/api/v1/plans/demo/nope/cards",
            Some(WHOLE),
            Some("w"),
            Some(body),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["code"], "out_of_scope");
}

#[tokio::test]
async fn the_route_must_name_a_plan_of_the_project() {
    let s = setup().await;
    let body = json!({"code": "N4", "title": "T", "fields": {"type": {"name": "op"}}});
    for uri in [
        "/api/v1/plans/demo/nope/cards",
        "/api/v1/plans/nope/p1/cards",
        "/api/v1/plans/demo/x/cards",
    ] {
        let (status, answer) = s
            .send("POST", uri, Some(&s.owner), Some("k"), Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {answer}");
    }
    // A session bound to p1 cannot tell a missing plan from one outside its scope.
    for uri in [
        "/api/v1/plans/demo/nope/cards",
        "/api/v1/plans/demo/p2/cards",
    ] {
        let (status, _) = s
            .send("POST", uri, Some(SESSION), Some("k"), Some(body.clone()))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn bad_bodies_are_refused_at_their_path() {
    let s = setup().await;
    let ok = json!({"code": "N5", "title": "T", "fields": {"type": {"name": "op"}}});
    let with = |key: &str, value: Value| {
        let mut b = ok.clone();
        b[key] = value;
        b
    };
    let without = |key: &str| {
        let mut b = ok.clone();
        b.as_object_mut().unwrap().remove(key);
        b
    };
    let field = |name: &str, value: Value| {
        let mut b = ok.clone();
        b["fields"][name] = value;
        b
    };
    let link = |to: &str| field("links", json!({"items": [{"to": to, "kind": "start"}]}));
    for (body, code, path) in [
        (json!([]), "field_invalid", ""),
        (with("extra", json!(1)), "field_invalid", "/extra"),
        (without("code"), "field_invalid", "/code"),
        (without("title"), "field_invalid", "/title"),
        (with("code", json!("a1")), "field_invalid", "/code"),
        (with("code", json!("1A")), "field_invalid", "/code"),
        (
            with("code", json!("A".repeat(17))),
            "field_invalid",
            "/code",
        ),
        (with("code", json!(1)), "field_invalid", "/code"),
        (with("title", json!("  ")), "field_invalid", "/title"),
        (
            with("title", json!("x".repeat(201))),
            "field_invalid",
            "/title",
        ),
        (with("fields", json!([])), "field_invalid", "/fields"),
        (
            field("workflow", json!({"state": "doing"})),
            "field_invalid",
            "/fields/workflow",
        ),
        (
            field("lifecycle", json!({})),
            "field_invalid",
            "/fields/lifecycle",
        ),
        (field("audit", json!({})), "field_invalid", "/fields/audit"),
        (
            field("code", json!({"value": "N9"})),
            "field_invalid",
            "/fields/code",
        ),
        (
            field("plan", json!({"plan_id": 2})),
            "field_invalid",
            "/fields/plan/plan_id",
        ),
        (
            field("plan", json!({"lane": "l9"})),
            "field_invalid",
            "/fields/plan/lane",
        ),
        (
            field("type", json!({"name": "nope"})),
            "field_invalid",
            "/fields/type/name",
        ),
        (
            field("extra", json!({"model": "m"})),
            "field_invalid",
            "/fields/extra",
        ),
        (
            json!({"code": "N5", "title": "T", "fields": {"type": {"name": "code"}, "extra": {"model": 1}}}),
            "field_invalid",
            "/fields/extra/model",
        ),
        // Codes of no card of the project, here or in another project.
        (link("NOPE"), "field_invalid", "/fields/links/items/0/to"),
        (link("N5"), "field_invalid", "/fields/links/items/0/to"),
        // Targets are codes; an id is no code, even beside a code naming the same card.
        (
            field("links", json!({"items": [{"to": 1, "kind": "start"}]})),
            "field_invalid",
            "/fields/links/items/0/to",
        ),
        (
            field(
                "links",
                json!({"items": [{"to": "A1", "kind": "start"}, {"to": 1, "kind": "finish"}]}),
            ),
            "field_invalid",
            "/fields/links/items/1/to",
        ),
    ] {
        let (status, answer) = post(&s, &s.owner, "bad", body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {answer}");
        assert_eq!(answer["code"], code, "{body}: {answer}");
        assert_eq!(answer["detail"]["path"], path, "{body}: {answer}");
    }
    assert_eq!(
        s.get("/api/v1/cards/demo/N5", &s.owner).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn link_rules_and_taken_codes_are_refused() {
    let s = setup().await;
    let body = |code: &str, links: Value| json!({"code": code, "title": "T", "fields": {"type": {"name": "op"}, "links": {"items": links}}});
    let (status, answer) = post(&s, &s.owner, "k1", body("A1", json!([]))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["code"], "conflict");
    assert_eq!(answer["detail"], json!({"constraint": "card_code_taken"}));

    let twice = json!([{"to": "A1", "kind": "start"}, {"to": "A1", "kind": "start"}]);
    let (status, answer) = post(&s, &s.owner, "k2", body("N6", twice)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["code"], "conflict");
    assert_eq!(answer["detail"]["message"], "link_exists", "{answer}");

    let archived = json!([{"to": "Z1", "kind": "start"}]);
    let (status, answer) = post(&s, &s.owner, "k3", body("N6", archived)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "card_archived");
    assert_eq!(answer["detail"]["cards"][0]["ref"], "demo/Z1", "{answer}");
}

#[tokio::test]
async fn an_archived_plan_takes_no_new_cards() {
    let s = setup().await;
    s.whole_project_session().await;
    let before = json!({"code": "N7", "title": "T", "fields": {"type": {"name": "op"}}});
    let (status, first) = post(&s, &s.owner, "a0", before.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    sqlx::query("UPDATE plan SET status = 'archived' WHERE id = 1")
        .execute(s.store.pool())
        .await
        .unwrap();
    let body = json!({"code": "N8", "title": "T", "fields": {"type": {"name": "op"}}});
    let (status, answer) = post(&s, &s.owner, "a1", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    assert_eq!(answer["code"], "plan_archived");
    // Sessions are refused for their scope first.
    let body = json!({"code": "N8", "title": "T", "fields": {"type": {"name": "op"}}});
    let (status, _) = s
        .send("POST", CARDS, Some(WHOLE), Some("a2"), Some(body))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A write made before the plan was archived still replays.
    assert_eq!(
        post(&s, &s.owner, "a0", before).await,
        (StatusCode::CREATED, first)
    );
}

#[tokio::test]
async fn a_type_listing_an_undefined_schema_refuses_new_cards() {
    let s = setup().await;
    sqlx::query(
        r#"UPDATE schema_def SET body = '{"types": {"code": {"schemas": ["extra", "later"]}, "op": {"schemas": []}}}'
           WHERE name = 'type' AND plan_id IS NULL"#,
    )
    .execute(s.store.pool())
    .await
    .unwrap();
    let cards = card_count(&s).await;
    // With or without data under the undefined name.
    for (key, fields) in [
        ("u1", json!({"type": {"name": "code"}})),
        ("u2", json!({"type": {"name": "code"}, "later": {"x": 1}})),
    ] {
        let body = json!({"code": "N1", "title": "N1", "fields": fields});
        let (status, answer) = post(&s, &s.owner, key, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert_eq!(answer["code"], "schema_incompatible", "{answer}");
        assert_eq!(
            answer["detail"]["issues"],
            json!([{"reason": "unknown_schema", "detail": "later",
                    "path": "/types/code/schemas/1"}])
        );
    }
    assert_eq!(card_count(&s).await, cards);
    // A type whose schemas are all defined still adds cards.
    let body = json!({"code": "N2", "title": "N2", "fields": {"type": {"name": "op"}}});
    let (status, answer) = post(&s, &s.owner, "u3", body).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}
