//! The store's transaction: lock waits, and writes that fail part way.

use crate::backend::{Backend, Table};
use crate::world::{SECRET, SHORT_BUSY, World, code};
use axum::http::StatusCode;
use cardplan_server::store::{
    Base, Decision, ReadPlan, Reject, Snapshot, StoreError, WriteLogic, WriteRequest,
};
use serde_json::json;

/// A write that cannot get the write lock in time is 503 `busy`, and changes nothing.
pub async fn a_held_write_lock_answers_busy<B: Backend>() {
    let mut w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    w.restart_with(SECRET, SHORT_BUSY).await;
    let before = counts(&w).await;
    let held = w.backend.hold_write_lock().await;
    let owner = w.owner.clone();
    let answer = w
        .status(
            &owner,
            "A",
            "c1",
            json!({"note": "x", "ifVersion": {"workflow": 1}}),
        )
        .await;
    assert_eq!(
        (answer.0, code(&answer)),
        (StatusCode::SERVICE_UNAVAILABLE, "busy"),
        "{}",
        answer.1
    );
    drop(held);
    assert_eq!(counts(&w).await, before);
    assert_eq!(w.versions("A").await["workflow"], 1);
}

/// When storing the event, an inbox item or the receipt fails, the whole write rolls
/// back: the card keeps its state, and no row is added to any table.
pub async fn a_failed_event_inbox_or_receipt_insert_rolls_the_write_back<B: Backend>() {
    let body = json!({"to": "doing", "force": true, "ask": ["why?"], "ifVersion": {"workflow": 1}});
    // Without a failing insert the same write applies and adds an inbox item.
    let w = World::<B>::demo().await;
    w.add("p1", "A", "code", &[]).await;
    let owner = w.owner.clone();
    w.ok(w.status(&owner, "A", "c1", body.clone())).await;
    assert_eq!(w.backend.count(Table::Inbox).await, 1);
    for table in [Table::Event, Table::Inbox, Table::Receipt] {
        let w = World::<B>::demo().await;
        w.add("p1", "A", "code", &[]).await;
        let before = counts(&w).await;
        w.backend.fail_inserts(table).await;
        let owner = w.owner.clone();
        let body = body.clone();
        let answer = w.status(&owner, "A", "c1", body).await;
        assert_eq!(
            answer.0,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{table:?}: {}",
            answer.1
        );
        assert_eq!(counts(&w).await, before, "{table:?}");
        assert_eq!(
            w.card("A").await["fields"]["workflow"]["state"],
            "todo",
            "{table:?}"
        );
    }
}

async fn counts<B: Backend>(w: &World<B>) -> Vec<i64> {
    let mut counts = vec![];
    for table in [
        Table::Card,
        Table::Index,
        Table::Event,
        Table::Inbox,
        Table::Receipt,
    ] {
        counts.push(w.backend.count(table).await);
    }
    counts
}

/// A write refused as a bug commits nothing: no change, event or receipt. The core
/// refuses a module whose `on_change` touched fields the checks already ran on as such a
/// bug, before any change reaches the store, and the status, create and edit writes hand
/// it to the store as a 500 refusal. Plugins cannot reach built-in fields through the
/// server's registry, so this case sends that refusal from a logic of its own; the core's
/// own tests cover the refusal itself.
pub async fn a_write_refused_as_a_bug_commits_nothing<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    let before = counts(&w).await;
    let card = w.card("A").await;
    let request = WriteRequest {
        write_id: "bug-1".into(),
        identity: w.owner_identity("cli"),
        route: cardplan_server::store::Route {
            project: Some("demo".into()),
            card: Some("A".into()),
            ..Default::default()
        },
        request_hash: vec![2; 32],
        body: b"{}".to_vec(),
    };
    let out = w.app.write(&request, &Bug).await;
    assert!(matches!(out, Err(StoreError::Internal(_))), "{out:?}");
    assert_eq!(counts(&w).await, before);
    assert_eq!(w.card("A").await, card);
}

/// Refuses the write as a bug, as the write logic answers the core's refusal.
struct Bug;

impl WriteLogic for Bug {
    fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }
    fn decide(&self, _: &Snapshot, _: &WriteRequest) -> Result<Decision, Reject> {
        Err(Reject {
            status: 500,
            code: "internal".into(),
            detail: json!({"message": "on_change changed checked fields of workflow"}),
        })
    }
}
