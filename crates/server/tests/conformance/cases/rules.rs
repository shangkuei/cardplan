//! Counterexamples to the per-operation checks: archiving, merging, links, claims and
//! the content edit rules, each as one sequence of writes.

use crate::backend::Backend;
use crate::world::{World, code};
use axum::http::StatusCode;
use cardplan_server::store::{
    Base, Change, Decision, EventRow, Outcome, ReadPlan, Reject, Snapshot, WriteLogic, WriteRequest,
};
use serde_json::{Value, json};

fn refused(answer: &(StatusCode, Value), status: StatusCode, want: &str) {
    assert_eq!((answer.0, code(answer)), (status, want), "{}", answer.1);
}

const UNPROCESSABLE: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;

/// Moves `code` to `to` as the owner with force, sending the current workflow version.
async fn force_to<B: Backend>(w: &World<B>, code: &str, to: &str, key: &str) {
    let mut body = json!({"to": to, "force": true, "ignoreGates": true});
    body["ifVersion"] = w.if_version(code, &["workflow"]).await;
    let owner = w.owner.clone();
    w.ok(w.status(&owner, code, key, body)).await;
}

/// Merges `code` into `into` (`None` unmerges) as the owner.
async fn merge<B: Backend>(
    w: &World<B>,
    code: &str,
    into: Option<&str>,
    key: &str,
) -> (StatusCode, Value) {
    let body = json!({
        "fields": {"lifecycle": {"merged_into": into}},
        "ifVersion": w.if_version(code, &["lifecycle"]).await,
    });
    w.edit(code, key, body).await
}

async fn lifecycle<B: Backend>(w: &World<B>, code: &str) -> u64 {
    w.versions(code).await["lifecycle"].as_u64().unwrap()
}

async fn archive<B: Backend>(w: &World<B>, code: &str, key: &str) -> (StatusCode, Value) {
    let v = lifecycle(w, code).await;
    w.archive(code, true, key, v).await
}

async fn unarchive<B: Backend>(w: &World<B>, code: &str, key: &str) -> (StatusCode, Value) {
    let v = lifecycle(w, code).await;
    w.archive(code, false, key, v).await
}

/// A→B, both todo: archive A, archive B, then unarchiving A is `card_archived`.
pub async fn unarchiving_onto_an_archived_unfinished_target_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "B", "op", &[]).await;
    w.add("p1", "A", "op", &[("B", "start")]).await;
    w.ok(archive(&w, "A", "a1")).await;
    w.ok(archive(&w, "B", "a2")).await;
    refused(
        &unarchive(&w, "A", "a3").await,
        UNPROCESSABLE,
        "card_archived",
    );
}

/// A→B: archive A, merge B into C, archive B; unarchiving A succeeds, B being closed.
pub async fn unarchiving_onto_a_target_closed_by_merge_succeeds<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "B", "op", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    w.add("p1", "A", "op", &[("B", "start")]).await;
    w.ok(archive(&w, "A", "a1")).await;
    w.ok(merge(&w, "B", Some("C"), "m1")).await;
    w.ok(archive(&w, "B", "a2")).await;
    w.ok(unarchive(&w, "A", "a3")).await;
}

/// B merged into C, then C archived: B's type can still change.
pub async fn a_merged_cards_type_changes_after_its_target_is_archived<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "B", "op", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    w.ok(merge(&w, "B", Some("C"), "m1")).await;
    w.ok(archive(&w, "C", "a1")).await;
    let body = json!({"fields": {"type": {"name": "code"}}, "ifVersion": w.if_version("B", &["type"]).await});
    w.ok(w.edit("B", "t1", body)).await;
    assert_eq!(w.card("B").await["fields"]["type"]["name"], "code");
}

/// B merged into C and archived: unmerging it directly, and unarchiving it before
/// unmerging, both succeed.
pub async fn a_merged_archived_card_unmerges_either_way<B: Backend>() {
    for unarchive_first in [false, true] {
        let w = World::<B>::demo().await;
        w.add("p1", "B", "op", &[]).await;
        w.add("p1", "C", "op", &[]).await;
        w.ok(merge(&w, "B", Some("C"), "m1")).await;
        w.ok(archive(&w, "B", "a1")).await;
        if unarchive_first {
            w.ok(unarchive(&w, "B", "a2")).await;
        }
        w.ok(merge(&w, "B", None, "m2")).await;
        let lifecycle = &w.card("B").await["fields"]["lifecycle"];
        assert_eq!(lifecycle.get("merged_into"), None, "{lifecycle}");
    }
}

/// After a session's first claim succeeds, a write with no move (`pr`, `todo`, or a
/// note on the state the card is in) to a card it holds no claim on is `bad_transition`.
pub async fn a_session_reports_only_on_cards_it_claimed<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A1", "op", &[]).await;
    w.add("p1", "B1", "op", &[]).await;
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    let claimed = w
        .ok(w.status(
            &session,
            "A1",
            "c1",
            json!({"to": "doing", "ifVersion": {"workflow": 1}}),
        ))
        .await;
    for (key, mut body) in [
        ("c2", json!({"pr": 1})),
        ("c3", json!({"todo": ["x"]})),
        ("c4", json!({"to": "todo", "note": "x"})),
    ] {
        body["ifVersion"] = json!({"workflow": 1});
        refused(
            &w.status(&session, "B1", key, body).await,
            UNPROCESSABLE,
            "bad_transition",
        );
    }
    // The same note is fine on the card the session holds.
    let held = json!({"note": "x", "ifVersion": {"workflow": 2}, "claimId": claimed["claimId"]});
    w.ok(w.status(&session, "A1", "c5", held)).await;
}

/// An imported card in an active state carries no claim: a session's write to it is
/// `already_claimed`.
pub async fn an_imported_active_card_is_already_claimed<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A1", "op", &[]).await;
    let plan = &w.card("A1").await["fields"]["plan"];
    // As an import stores it: an active state, no claim.
    let fields = json!({
        "plan": {"_v": 1, "project_id": plan["project_id"], "plan_id": plan["plan_id"]},
        "type": {"_v": 1, "name": "op"},
        "workflow": {"_v": 1, "state": "doing"},
        "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": []},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
    });
    let request = WriteRequest {
        write_id: "import-1".into(),
        identity: w.owner_identity("import"),
        route: cardplan_server::store::Route {
            project: Some("demo".into()),
            ..Default::default()
        },
        request_hash: vec![1; 32],
        body: b"{}".to_vec(),
    };
    let import = Import {
        code: "I1".into(),
        fields,
    };
    let out = w.app.write(&request, &import).await.unwrap();
    assert!(matches!(out, Outcome::Applied { .. }), "{out:?}");
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    let note = json!({"note": "mine", "ifVersion": {"workflow": 1}});
    refused(
        &w.status(&session, "I1", "c1", note).await,
        StatusCode::CONFLICT,
        "already_claimed",
    );
}

/// An import of one card as it stands, with no claim.
struct Import {
    code: String,
    fields: Value,
}

impl WriteLogic for Import {
    fn plan_reads(&self, _: &Base, _: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }
    fn decide(&self, snapshot: &Snapshot, _: &WriteRequest) -> Result<Decision, Reject> {
        Ok(Decision {
            changes: vec![
                Change::InsertCard {
                    id: None,
                    title: self.code.clone(),
                    fields: {
                        let mut fields = self.fields.clone();
                        fields["code"] = json!({"_v": 1, "value": self.code});
                        fields
                    },
                    indexed: vec![],
                },
                Change::Event(EventRow {
                    kind: "content".into(),
                    project_id: snapshot.base.auth.project_id,
                    card: Some(cardplan_server::store::CardRef::New(0)),
                    payload: Some(json!({"op": "import"})),
                    ..EventRow::default()
                }),
            ],
            status: 201,
            response: json!({}),
            claim_hash: None,
        })
    }
}

/// Adding a card with a finish link to a type its type's `finish_targets` leaves out is
/// `link_target_invalid`.
pub async fn adding_a_finish_link_outside_finish_targets_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "O1", "op", &[]).await;
    let body = json!({"code": "N1", "title": "N1", "fields": {
        "type": {"name": "code"}, "links": {"items": [{"to": "O1", "kind": "finish"}]}}});
    refused(
        &w.post("/api/v1/plans/demo/p1/cards", "n1", body).await,
        UNPROCESSABLE,
        "link_target_invalid",
    );
}

/// The same `(to, kind)` twice in one list of link items is `link_exists`.
pub async fn the_same_link_twice_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "T", "op", &[]).await;
    w.add("p1", "A", "op", &[]).await;
    let items = json!([{"to": "T", "kind": "start"}, {"to": "T", "kind": "start"}]);
    let body = json!({"code": "N1", "title": "N1", "fields": {"type": {"name": "op"}, "links": {"items": items}}});
    let added = w.post("/api/v1/plans/demo/p1/cards", "n1", body).await;
    let edit = json!({"fields": {"links": {"items": items}}, "ifVersion": w.if_version("A", &["links"]).await});
    let edited = w.edit("A", "e1", edit).await;
    for answer in [added, edited] {
        refused(&answer, StatusCode::CONFLICT, "conflict");
        assert_eq!(answer.1["detail"]["message"], "link_exists", "{}", answer.1);
    }
}

/// A finished card can be archived while unfinished cards still point at it.
pub async fn a_finished_card_archives_while_cards_point_at_it<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "T", "op", &[]).await;
    w.add("p1", "A", "op", &[("T", "start")]).await;
    force_to(&w, "T", "merged", "f1").await;
    w.ok(archive(&w, "T", "a1")).await;
    assert_eq!(w.card("A").await["fields"]["workflow"]["state"], "todo");
}

/// A token bound twice to the same plan is refused.
pub async fn a_token_bound_twice_to_one_plan_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    let (id, _) = w.session("s1", &["demo/p1"]).await;
    let out = w.bind("b1", id, &["demo/p1"]).await;
    assert_eq!(out_code(&out), "conflict", "{out:?}");
    let twice = w
        .issue(
            "s2",
            json!({"actor": "a", "scope": "session", "plans": ["demo/p2", "demo/p2"]}),
        )
        .await;
    assert_eq!(out_code(&twice), "conflict", "{twice:?}");
}

fn out_code(out: &Outcome) -> String {
    match out {
        Outcome::Rejected(r) => r.code().to_owned(),
        other => format!("{other:?}"),
    }
}

/// After an unmerge the card is checked against its own links again: a start link to an
/// archived unfinished card refuses it.
pub async fn an_unmerge_checks_the_cards_upstream<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "X", "op", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    w.add("p1", "B", "op", &[("X", "start")]).await;
    w.ok(merge(&w, "B", Some("C"), "m1")).await;
    // B is closed while merged, so X may be archived.
    w.ok(archive(&w, "X", "a1")).await;
    refused(
        &merge(&w, "B", None, "m2").await,
        UNPROCESSABLE,
        "card_archived",
    );
}

/// Merging an active card needs the owner's force; with it the claim is cleared and the
/// workflow gets a new version.
pub async fn merging_an_active_card_needs_force<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    w.ok(w.status(
        &session,
        "A",
        "c1",
        json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    ))
    .await;
    refused(
        &merge(&w, "A", Some("C"), "m1").await,
        UNPROCESSABLE,
        "card_active",
    );
    let body = json!({
        "fields": {"lifecycle": {"merged_into": "C"}},
        "ifVersion": w.if_version("A", &["lifecycle"]).await,
        "force": true,
    });
    let merged = w.ok(w.edit("A", "m2", body)).await;
    assert_eq!(merged["versions"]["workflow"], 3, "{merged}");
    let workflow = &w.card("A").await["fields"]["workflow"];
    assert_eq!(workflow["claimed"], false, "{workflow}");
}

/// Unmerging a card that was active when merged moves it to the workflow's start.
pub async fn unmerging_returns_an_active_card_to_the_start<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "op", &[]).await;
    w.add("p1", "C", "op", &[]).await;
    force_to(&w, "A", "doing", "f1").await;
    let body = json!({
        "fields": {"lifecycle": {"merged_into": "C"}},
        "ifVersion": w.if_version("A", &["lifecycle"]).await,
        "force": true,
    });
    w.ok(w.edit("A", "m1", body)).await;
    assert_eq!(w.card("A").await["fields"]["workflow"]["state"], "doing");
    w.ok(merge(&w, "A", None, "m2")).await;
    assert_eq!(w.card("A").await["fields"]["workflow"]["state"], "todo");
}

/// A card with a PR moving into review with `pr: null` is `field_required`.
pub async fn review_with_the_pr_cleared_is_field_required<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "code", &[]).await;
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    let claimed = w
        .ok(w.status(
            &session,
            "A",
            "c1",
            json!({"to": "doing", "ifVersion": {"workflow": 1}, "pr": 3}),
        ))
        .await;
    let body = json!({"to": "review", "pr": null, "ifVersion": {"workflow": 2}, "claimId": claimed["claimId"]});
    refused(
        &w.status(&session, "A", "c2", body).await,
        UNPROCESSABLE,
        "field_required",
    );
}

/// Changing a link target's type so that the source's `finish_targets` no longer allow
/// it is `link_target_invalid`.
pub async fn retyping_a_finish_target_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "T", "op", &[]).await;
    w.add("p1", "A", "task", &[("T", "finish")]).await;
    let body = json!({"fields": {"type": {"name": "code"}}, "ifVersion": w.if_version("T", &["type"]).await});
    refused(
        &w.edit("T", "t1", body).await,
        UNPROCESSABLE,
        "link_target_invalid",
    );
}

/// A revoked token is 401 even for a code that does not exist; a session's code outside
/// its plans is 403 whether or not the card exists.
pub async fn revoked_and_out_of_scope_tokens_tell_nothing<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p2", "P2", "op", &[]).await;
    let (id, revoked) = w.session("s1", &["demo/p1"]).await;
    let (_, session) = w.session("s2", &["demo/p1"]).await;
    assert!(matches!(w.revoke("r1", id).await, Outcome::Applied { .. }));
    let note = json!({"note": "x", "ifVersion": {"workflow": 1}});
    let answer = w.status(&revoked, "NOPE", "c1", note.clone()).await;
    assert_eq!(answer.0, StatusCode::UNAUTHORIZED, "{}", answer.1);
    for (code_, key) in [("P2", "c2"), ("NOPE", "c3")] {
        let answer = w.status(&session, code_, key, note.clone()).await;
        assert_eq!(answer.0, StatusCode::FORBIDDEN, "{code_}: {}", answer.1);
    }
}
