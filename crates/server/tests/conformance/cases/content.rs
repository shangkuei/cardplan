//! Content edits and schema writes: how fields merge, and what a request may not carry.

use crate::backend::Backend;
use crate::world::{World, code};
use axum::http::StatusCode;
use serde_json::json;

const UNPROCESSABLE: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;

/// An edit merges `plan` field by field: the card stays in its project and plan,
/// `phase: null` clears the phase, and the lane it did not send is kept.
pub async fn an_edit_merges_the_plan_fields<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    let set = json!({"fields": {"plan": {"lane": "l1", "phase": "f1"}}, "ifVersion": {"plan": 1}});
    w.ok(w.edit("A", "e1", set)).await;
    let before = w.card("A").await["fields"]["plan"].clone();
    let clear = json!({"fields": {"plan": {"phase": null}}, "ifVersion": {"plan": 2}});
    w.ok(w.edit("A", "e2", clear)).await;
    let plan = w.card("A").await["fields"]["plan"].clone();
    assert_eq!(plan["lane"], "l1", "{plan}");
    assert_eq!(plan.get("phase"), None, "{plan}");
    assert_eq!(
        (&plan["project_id"], &plan["plan_id"]),
        (&before["project_id"], &before["plan_id"])
    );
}

/// A schema write that is not a compatible change of the stored layer is
/// `schema_incompatible`.
pub async fn an_incompatible_schema_put_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    let narrowed = json!({"properties": {
        "model": {"type": "integer", "x-indexed": true},
        "tag": {"type": "string"},
    }});
    let answer = w.put_schema("extra", "e2", narrowed, 1).await;
    assert_eq!(
        (answer.0, code(&answer)),
        (UNPROCESSABLE, "schema_incompatible"),
        "{}",
        answer.1
    );
}

/// A request that carries a schema version (`_v`) in its fields is `field_invalid`.
pub async fn a_request_carrying_versions_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "code", &[]).await;
    let edit = json!({"fields": {"extra": {"_v": 5, "model": "m"}}, "ifVersion": {"extra": 0}});
    let answer = w.edit("A", "e1", edit).await;
    assert_eq!(
        (answer.0, code(&answer)),
        (UNPROCESSABLE, "field_invalid"),
        "{}",
        answer.1
    );
    let add = json!({"code": "N", "title": "N", "fields": {"type": {"name": "op", "_v": 1}}});
    let answer = w.post("/api/v1/plans/demo/p1/cards", "n1", add).await;
    assert_eq!(
        (answer.0, code(&answer)),
        (UNPROCESSABLE, "field_invalid"),
        "{}",
        answer.1
    );
}

/// An edit without the `ifVersion` of a key it changes is `if_version_missing`.
pub async fn an_edit_without_the_changed_keys_version_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    let answer = w
        .edit("A", "e1", json!({"title": "Renamed", "fields": {"plan": {"lane": "l1"}}, "ifVersion": {"plan": 1}}))
        .await;
    assert_eq!(
        (answer.0, code(&answer)),
        (StatusCode::BAD_REQUEST, "if_version_missing"),
        "{}",
        answer.1
    );
    assert_eq!(answer.1["detail"]["keys"], json!(["title"]), "{}", answer.1);
    assert_eq!(w.card("A").await["title"], "Card A");
}

/// An edit that sets `lifecycle.archived_at` is `field_invalid`: archiving has its own
/// write.
pub async fn an_edit_setting_archived_at_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    let edit = json!({
        "fields": {"lifecycle": {"archived_at": "2026-12-12T00:00:00.000Z"}},
        "ifVersion": {"lifecycle": 1},
    });
    let answer = w.edit("A", "e1", edit).await;
    assert_eq!(
        (answer.0, code(&answer)),
        (UNPROCESSABLE, "field_invalid"),
        "{}",
        answer.1
    );
}
