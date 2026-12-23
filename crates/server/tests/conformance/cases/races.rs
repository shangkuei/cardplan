//! Writes that meet at the same time. Each case runs both writes at once and accepts
//! either commit order, checking what must hold in both.

use crate::backend::{Backend, Table};
use crate::world::{Answer, World, at_once, code};
use axum::http::StatusCode;
use cardplan_server::store::Outcome;
use serde_json::{Value, json};
use std::sync::Arc;

/// A card A of type `code` claimed by a session; returns the session and its claim id.
async fn claimed<B: Backend>(w: &World<B>) -> (String, Value) {
    w.add("p1", "A", "code", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    let claimed = w
        .ok(w.status(
            &session,
            "A",
            "c1",
            json!({"to": "doing", "ifVersion": {"workflow": 1}}),
        ))
        .await;
    (session, claimed["claimId"].clone())
}

fn report(claim_id: &Value) -> Value {
    json!({"note": "report", "todo": ["check"], "ifVersion": {"workflow": 2}, "claimId": claim_id})
}

/// The owner archives (with force) a card while its session reports on it: the archive
/// always applies and releases the claim; the report either applied first or is refused,
/// and leaves nothing.
pub async fn an_owner_archive_races_a_session_report<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    let (session, claim_id) = claimed(&w).await;
    let archive = json!({"ifVersion": {"lifecycle": 1}, "force": true});
    let counts = rows(&w).await;
    let (archived, reported) = at_once(
        &w,
        |w| async move { w.post("/api/v1/cards/demo/A/archive", "a1", archive).await },
        |w| async move { w.status(&session, "A", "c2", report(&claim_id)).await },
    )
    .await;
    assert_eq!(archived.0, StatusCode::OK, "{}", archived.1);
    let card = w.card("A").await;
    assert!(
        card["fields"]["lifecycle"]["archived_at"].is_string(),
        "{card}"
    );
    assert_eq!(card["fields"]["workflow"]["claimed"], false, "{card}");
    report_applied_or_refused(&w, counts, &reported, &["card_archived"]).await;
}

/// The owner merges (with force) a card while its session reports on it: the merge
/// always applies; a report that comes later is `card_merged`.
pub async fn an_owner_merge_races_a_session_report<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    let (session, claim_id) = claimed(&w).await;
    let merge = json!({"fields": {"lifecycle": {"merged_into": "C"}}, "ifVersion": {"lifecycle": 1}, "force": true});
    let (s, c) = (session.clone(), claim_id.clone());
    let counts = rows(&w).await;
    let (merged, reported) = at_once(
        &w,
        |w| async move { w.edit("A", "m1", merge).await },
        |w| async move { w.status(&s, "A", "c2", report(&c)).await },
    )
    .await;
    assert_eq!(merged.0, StatusCode::OK, "{}", merged.1);
    report_applied_or_refused(&w, counts, &reported, &["card_merged"]).await;
    // Whatever the order was, a report now comes after the merge.
    let versions = w.versions("A").await;
    let later = json!({"note": "late", "ifVersion": {"workflow": versions["workflow"]}, "claimId": claim_id});
    let late = w.status(&session, "A", "c3", later).await;
    assert_eq!(code(&late), "card_merged", "{}", late.1);
}

/// A report that lost a race was refused with one of `codes` and left no inbox item; one
/// that won stored its item.
async fn report_applied_or_refused<B: Backend>(
    w: &World<B>,
    before: Rows,
    reported: &Answer,
    codes: &[&str],
) {
    let applied = i64::from(reported.0 == StatusCode::OK);
    if applied == 0 {
        assert!(
            codes.contains(&code(reported)),
            "{}: {}",
            reported.0,
            reported.1
        );
    }
    // The owner's write, plus the report's when it applied: event, receipt, inbox item.
    assert_eq!(rows(w).await, before.plus(1 + applied, applied));
}

/// Event, receipt and inbox rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rows(i64, i64, i64);

impl Rows {
    /// `writes` more events and receipts and `inbox` more inbox items.
    fn plus(self, writes: i64, inbox: i64) -> Self {
        Self(self.0 + writes, self.1 + writes, self.2 + inbox)
    }
}

async fn rows<B: Backend>(w: &World<B>) -> Rows {
    Rows(
        w.backend.count(Table::Event).await,
        w.backend.count(Table::Receipt).await,
        w.backend.count(Table::Inbox).await,
    )
}

/// A session writes while its token is revoked: the revoke applies, and the write either
/// applied before it or is 401 and wrote nothing. After both, the token writes nothing.
pub async fn a_revocation_races_a_session_write<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    w.add("p1", "A", "op", &[]).await;
    let (id, session) = w.session("s1", &["demo/p1"]).await;
    let s = session.clone();
    let before = rows(&w).await;
    let (written, revoked) = at_once(
        &w,
        |w| async move {
            let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
            w.status(&s, "A", "c1", body).await
        },
        |w| async move { w.revoke("r1", id).await },
    )
    .await;
    assert!(matches!(revoked, Outcome::Applied { .. }), "{revoked:?}");
    let workflow = w.versions("A").await["workflow"].clone();
    let applied = match written.0 {
        StatusCode::OK => 1,
        StatusCode::UNAUTHORIZED => 0,
        other => panic!("{other}: {}", written.1),
    };
    assert_eq!(workflow, 1 + applied);
    // The revoke's rows, and the write's only when it applied.
    assert_eq!(rows(&w).await, before.plus(1 + applied, 0));
    let after = w
        .status(
            &session,
            "A",
            "c2",
            json!({"note": "x", "ifVersion": {"workflow": workflow}}),
        )
        .await;
    assert_eq!(after.0, StatusCode::UNAUTHORIZED, "{}", after.1);
}

/// Two write ids take the same project slug, plan slug, card code or reserved number at
/// once: one applies, the other is `conflict` naming the taken key.
pub async fn two_write_ids_take_one_slug_at_once<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    let cases = [
        (
            "/api/v1/projects",
            json!({"slug": "twin"}),
            "project_slug_taken",
        ),
        (
            "/api/v1/plans",
            json!({"project": "demo", "slug": "twin", "title": "Twin", "workflows": {"default": "merge"}}),
            "plan_slug_taken",
        ),
        (
            "/api/v1/plans/demo/p1/cards",
            json!({"code": "TWIN", "title": "Twin", "fields": {"type": {"name": "op"}}}),
            "card_code_taken",
        ),
        (
            "/api/v1/reservations",
            json!({"namespace": "test", "value": "t-1", "card": "demo/TWIN"}),
            "reservation_taken",
        ),
    ];
    for (i, (uri, body, taken)) in cases.into_iter().enumerate() {
        let (x, y) = (format!("x{i}"), format!("y{i}"));
        let (b1, b2) = (body.clone(), body.clone());
        let before = rows(&w).await;
        let (a, b) = at_once(
            &w,
            |w| async move { w.post(uri, &x, b1).await },
            |w| async move { w.post(uri, &y, b2).await },
        )
        .await;
        let mut answers = [a, b];
        answers.sort_by_key(|a| a.0);
        let [won, lost] = answers;
        assert!(won.0.is_success(), "{uri}: {}", won.1);
        assert_eq!(
            (lost.0, code(&lost)),
            (StatusCode::CONFLICT, "conflict"),
            "{uri}: {}",
            lost.1
        );
        assert_eq!(lost.1["detail"]["constraint"], taken, "{uri}: {}", lost.1);
        // Only the winner's event and receipt.
        assert_eq!(rows(&w).await, before.plus(1, 0), "{uri}");
    }
}

/// The owner changes a data schema while a session moves a card of a type using it into
/// review: neither waits on the other's versions, so both apply.
pub async fn a_schema_change_and_a_session_review_both_apply<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    let (session, claim_id) = claimed(&w).await;
    let extra = json!({"properties": {
        "model": {"type": "string", "x-indexed": true},
        "tag": {"type": "string"},
        "size": {"type": "integer"},
    }});
    let review =
        json!({"to": "review", "pr": 4, "ifVersion": {"workflow": 2}, "claimId": claim_id});
    let (put, reviewed) = at_once(
        &w,
        |w| async move { w.put_schema("extra", "e2", extra, 1).await },
        |w| async move { w.status(&session, "A", "c2", review).await },
    )
    .await;
    assert!(put.0.is_success(), "{}", put.1);
    assert_eq!(reviewed.0, StatusCode::OK, "{}", reviewed.1);
    assert_eq!(w.card("A").await["fields"]["workflow"]["state"], "review");
    let schemas = w.ok(w.get("/api/v1/schemas/demo")).await;
    let extra = schemas["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "extra")
        .cloned()
        .unwrap();
    assert_eq!(
        extra["definition"]["properties"]["size"],
        json!({"type": "integer"}),
        "{extra}"
    );
}

/// A→B and B→A are linked at once: one applies, the other is `link_cycle`.
pub async fn links_both_ways_at_once_leave_no_cycle<B: Backend>() {
    let w = Arc::new(World::<B>::demo().await);
    w.add("p1", "A", "op", &[]).await;
    w.add("p1", "B", "op", &[]).await;
    let link = |to: &str| json!({"to": to, "kind": "start", "ifVersion": {"links": 1}});
    let (to_b, to_a) = (link("B"), link("A"));
    let before = rows(&w).await;
    let (ab, ba) = at_once(
        &w,
        |w| async move { w.post("/api/v1/cards/demo/A/links", "l1", to_b).await },
        |w| async move { w.post("/api/v1/cards/demo/B/links", "l2", to_a).await },
    )
    .await;
    let mut answers = [ab, ba];
    answers.sort_by_key(|a| a.0);
    let [won, lost] = answers;
    assert_eq!(won.0, StatusCode::OK, "{}", won.1);
    assert_eq!(code(&lost), "link_cycle", "{}: {}", lost.0, lost.1);
    assert_eq!(rows(&w).await, before.plus(1, 0));
}
