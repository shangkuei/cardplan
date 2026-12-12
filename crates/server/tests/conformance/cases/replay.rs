//! Claims and write ids: lost responses, replays, restarts and secret changes.

use crate::backend::{Backend, Table};
use crate::world::{SECRET, World, at_once, code};
use axum::http::StatusCode;
use cardplan_server::app::status;
use cardplan_server::store::Outcome;
use serde_json::json;
use std::sync::Arc;

/// Cards A1 and B1 (type `op`, p1) and a session bound to `demo/p1`.
async fn setup<B: Backend>() -> (World<B>, String) {
    let w = World::<B>::demo().await;
    w.add("p1", "A1", "op", &[]).await;
    w.add("p1", "B1", "op", &[]).await;
    let (_, session) = w.session("s1", &["demo/p1"]).await;
    (w, session)
}

/// Event, receipt and inbox rows.
async fn rows<B: Backend>(w: &World<B>) -> [i64; 3] {
    [
        w.backend.count(Table::Event).await,
        w.backend.count(Table::Receipt).await,
        w.backend.count(Table::Inbox).await,
    ]
}

fn claim() -> serde_json::Value {
    json!({"to": "doing", "ifVersion": {"workflow": 1}})
}

/// Two sessions claim the same todo card at once: one gets the claim, the other
/// `already_claimed`, and the loser leaves nothing behind.
pub async fn two_sessions_claim_one_todo_card_at_once<B: Backend>() {
    let (w, one) = setup::<B>().await;
    let (_, two) = w.session("s2", &["demo/p1"]).await;
    let w = Arc::new(w);
    let (events, receipts) = (
        w.backend.count(Table::Event).await,
        w.backend.count(Table::Receipt).await,
    );
    let (a, b) = at_once(
        &w,
        |w| async move { w.status(&one, "A1", "c1", claim()).await },
        |w| async move { w.status(&two, "A1", "c2", claim()).await },
    )
    .await;
    let mut answers = [a, b];
    answers.sort_by_key(|a| a.0);
    let [won, lost] = answers;
    assert_eq!(won.0, StatusCode::OK, "{}", won.1);
    assert!(won.1["claimId"].is_string(), "{}", won.1);
    assert_eq!(lost.0, StatusCode::CONFLICT, "{}", lost.1);
    assert_eq!(code(&lost), "already_claimed");
    // One status event and one receipt: the refusal wrote nothing.
    assert_eq!(w.backend.count(Table::Event).await, events + 1);
    assert_eq!(w.backend.count(Table::Receipt).await, receipts + 1);
    assert_eq!(w.versions("A1").await["workflow"], 2);
}

/// A lost response sent again with the same write id, nothing written since: the same
/// answer, nothing new stored.
pub async fn a_lost_response_replays_with_no_write_since<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let first = w.status(&session, "A1", "c1", claim()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let before = rows(&w).await;
    assert_eq!(w.status(&session, "A1", "c1", claim()).await, first);
    assert_eq!(rows(&w).await, before);
}

/// The same after later writes to the card: the replay answers what the write answered,
/// not the card's state now.
pub async fn a_lost_response_replays_after_later_writes<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let first = w.status(&session, "A1", "c1", claim()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let note =
        json!({"note": "later", "ifVersion": {"workflow": 2}, "claimId": first.1["claimId"]});
    w.ok(w.status(&session, "A1", "c2", note)).await;
    assert_eq!(w.versions("A1").await["workflow"], 3);
    assert_eq!(w.status(&session, "A1", "c1", claim()).await, first);
}

/// The same write id sent twice at once: both get the same versions and claim id, and
/// the write's inbox items are stored once.
pub async fn one_write_id_sent_twice_at_once_applies_once<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let w = Arc::new(w);
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}, "todo": ["flash it"], "ask": ["which port?"]});
    let before = rows(&w).await;
    let (s1, b1, s2, b2) = (session.clone(), body.clone(), session, body);
    let (a, b) = at_once(
        &w,
        |w| async move { w.status(&s1, "A1", "c1", b1).await },
        |w| async move { w.status(&s2, "A1", "c1", b2).await },
    )
    .await;
    assert_eq!(a.0, StatusCode::OK, "{}", a.1);
    assert_eq!(a, b);
    assert!(a.1["claimId"].is_string(), "{}", a.1);
    // One event, one receipt, the two items.
    assert_eq!(
        rows(&w).await,
        [before[0] + 1, before[1] + 1, before[2] + 2]
    );
    let mut texts: Vec<_> = w.inbox().await.iter().map(|i| i["text"].clone()).collect();
    texts.sort_by_key(ToString::to_string);
    assert_eq!(texts, [json!("flash it"), json!("which port?")]);
}

/// A write id already used for another card, or with another body, is `write_id_reused`.
pub async fn a_write_id_reused_for_another_card_or_body_is_refused<B: Backend>() {
    let (w, session) = setup::<B>().await;
    w.ok(w.status(&session, "A1", "c1", claim())).await;
    let other_card = w.status(&session, "B1", "c1", claim()).await;
    assert_eq!(
        (other_card.0, code(&other_card)),
        (StatusCode::UNPROCESSABLE_ENTITY, "write_id_reused")
    );
    let other_body = w
        .status(
            &session,
            "A1",
            "c1",
            json!({"to": "doing", "ifVersion": {"workflow": 1}, "note": "x"}),
        )
        .await;
    assert_eq!(
        (other_body.0, code(&other_body)),
        (StatusCode::UNPROCESSABLE_ENTITY, "write_id_reused")
    );
    assert_eq!(w.versions("B1").await["workflow"], 1);
}

/// The owner's forced takeover of an active card issues a claim, and its replay returns
/// the same claim id.
pub async fn a_forced_takeover_replays_its_claim<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let first_claim = w.ok(w.status(&session, "A1", "c1", claim())).await["claimId"].clone();
    let takeover = json!({"to": "review", "force": true, "ifVersion": {"workflow": 2}});
    let owner = w.owner.clone();
    let first = w.status(&owner, "A1", "t1", takeover.clone()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let claim_id = first.1["claimId"].as_str().unwrap().to_owned();
    let again = w.status(&owner, "A1", "t1", takeover).await;
    assert_eq!(again, first);
    // The new claim holds the card: the session's old one no longer does, the new one does.
    let old = json!({"note": "old", "ifVersion": {"workflow": 3}, "claimId": first_claim});
    let refused = w.status(&session, "A1", "t2", old).await;
    assert_eq!(
        (refused.0, code(&refused)),
        (StatusCode::CONFLICT, "already_claimed")
    );
    let new = json!({"note": "new", "ifVersion": {"workflow": 3}, "claimId": claim_id});
    w.ok(w.status(&session, "A1", "t3", new)).await;
}

/// A web write sent again answers the same.
pub async fn a_web_write_replays<B: Backend>() {
    let (w, _) = setup::<B>().await;
    let request = w.web_status(
        "web-1",
        "A1",
        &json!({"to": "doing", "ifVersion": {"workflow": 1}}),
    );
    let first = status::write(&w.app, w.app.registry(), &request)
        .await
        .unwrap();
    let Outcome::Applied { response, .. } = first else {
        panic!("{first:?}");
    };
    let again = status::write(&w.app, w.app.registry(), &request)
        .await
        .unwrap();
    let Outcome::Replayed(receipt) = again else {
        panic!("{again:?}");
    };
    assert_eq!(receipt.response, response);
    assert!(response["claimId"].is_string(), "{response}");
}

/// After a restart with the same secret, a replay still returns the same claim id.
pub async fn a_replay_after_a_restart_returns_the_claim<B: Backend>() {
    let (mut w, session) = setup::<B>().await;
    let first = w.status(&session, "A1", "c1", claim()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    w.restart(SECRET).await;
    assert_eq!(w.status(&session, "A1", "c1", claim()).await, first);
}

/// After the secret changed, replaying the claim is `claim_lost`.
pub async fn a_replayed_claim_after_a_new_secret_is_claim_lost<B: Backend>() {
    let (mut w, session) = setup::<B>().await;
    w.ok(w.status(&session, "A1", "c1", claim())).await;
    w.restart("another-secret-another-secret-another").await;
    let again = w.status(&session, "A1", "c1", claim()).await;
    assert_eq!(
        (again.0, code(&again)),
        (StatusCode::CONFLICT, "claim_lost")
    );
}

/// Review and note writes made with a claim issued no claim of their own: their replays
/// answer the original versions, even after the secret changed.
pub async fn review_and_note_replays_keep_their_versions<B: Backend>() {
    let (mut w, session) = setup::<B>().await;
    let claimed = w.ok(w.status(&session, "A1", "c1", claim())).await;
    let id = claimed["claimId"].clone();
    let review = json!({"to": "review", "ifVersion": {"workflow": 2}, "claimId": id});
    let note = json!({"note": "n", "ifVersion": {"workflow": 3}, "claimId": id});
    let reviewed = w.status(&session, "A1", "c2", review.clone()).await;
    let noted = w.status(&session, "A1", "c3", note.clone()).await;
    assert_eq!(reviewed.0, StatusCode::OK, "{}", reviewed.1);
    assert_eq!(noted.0, StatusCode::OK, "{}", noted.1);
    w.restart("another-secret-another-secret-another").await;
    assert_eq!(w.status(&session, "A1", "c2", review).await, reviewed);
    assert_eq!(w.status(&session, "A1", "c3", note).await, noted);
    assert_eq!(reviewed.1["versions"]["workflow"], 3);
    assert_eq!(noted.1["versions"]["workflow"], 4);
}

/// A revoked token's replay is 401, not the stored answer.
pub async fn a_revoked_tokens_replay_is_refused<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A1", "op", &[]).await;
    let (id, session) = w.session("s1", &["demo/p1"]).await;
    w.ok(w.status(&session, "A1", "c1", claim())).await;
    assert!(matches!(w.revoke("r1", id).await, Outcome::Applied { .. }));
    let again = w.status(&session, "A1", "c1", claim()).await;
    assert_eq!(again.0, StatusCode::UNAUTHORIZED, "{}", again.1);
}

/// Adding a card and issuing a token, sent again: the same card, and only the token's
/// id and metadata, never its secret.
pub async fn card_add_and_token_issue_replay<B: Backend>() {
    let w = World::<B>::demo().await;
    let body = json!({"code": "N1", "title": "New", "fields": {"type": {"name": "op"}}});
    let first = w
        .post("/api/v1/plans/demo/p1/cards", "n1", body.clone())
        .await;
    assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
    let cards = w.backend.count(Table::Card).await;
    assert_eq!(
        w.post("/api/v1/plans/demo/p1/cards", "n1", body).await,
        first
    );
    assert_eq!(w.backend.count(Table::Card).await, cards);

    let issue = json!({"actor": "env", "scope": "session", "plans": ["demo/p1"]});
    let Outcome::Applied { response, .. } = w.issue("t1", issue.clone()).await else {
        panic!("not applied");
    };
    assert!(response["token"].is_string());
    let Outcome::Replayed(receipt) = w.issue("t1", issue).await else {
        panic!("not replayed");
    };
    assert_eq!(receipt.response["id"], response["id"]);
    assert_eq!(receipt.response.get("token"), None, "{}", receipt.response);
}

/// A claim id sent once to recover a card does not carry over: the next note without it
/// is someone else's write.
pub async fn a_claim_recovered_once_does_not_carry_over<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let claimed = w.ok(w.status(&session, "A1", "c1", claim())).await;
    // Another session, as a new shell started with the claim id, recovers the card once.
    let (_, other) = w.session("s2", &["demo/p1"]).await;
    let recovered =
        json!({"note": "back", "ifVersion": {"workflow": 2}, "claimId": claimed["claimId"]});
    w.ok(w.status(&other, "A1", "c2", recovered)).await;
    let bare = w
        .status(
            &other,
            "A1",
            "c3",
            json!({"note": "again", "ifVersion": {"workflow": 3}}),
        )
        .await;
    assert_eq!(
        (bare.0, code(&bare)),
        (StatusCode::CONFLICT, "already_claimed")
    );
}

/// Moving an active card on to another active state, and notes, keep its claim.
pub async fn active_to_active_and_notes_keep_the_claim<B: Backend>() {
    let (w, session) = setup::<B>().await;
    let claimed = w.ok(w.status(&session, "A1", "c1", claim())).await;
    let id = claimed["claimId"].clone();
    let review = w
        .ok(w.status(
            &session,
            "A1",
            "c2",
            json!({"to": "review", "ifVersion": {"workflow": 2}, "claimId": id}),
        ))
        .await;
    assert_eq!(review.get("claimId"), None, "{review}");
    w.ok(w.status(
        &session,
        "A1",
        "c3",
        json!({"note": "n", "ifVersion": {"workflow": 3}, "claimId": id}),
    ))
    .await;
    // Still the same claim, and moving back issues none.
    let back = w
        .ok(w.status(
            &session,
            "A1",
            "c4",
            json!({"to": "doing", "ifVersion": {"workflow": 4}, "claimId": id}),
        ))
        .await;
    assert_eq!(back.get("claimId"), None, "{back}");
    let card = w.card("A1").await;
    assert_eq!(card["fields"]["workflow"]["claimed"], true, "{card}");
}
