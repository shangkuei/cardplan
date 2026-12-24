//! The card page `/cards/{project}/{code}`: what the card says by role, where it stands in
//! its workflow, what its next move still needs, the cards around it, its events and its
//! opening prompt.
#![cfg(all(feature = "plugin-cycle", feature = "plugin-hierarchy"))]

mod common;

use axum::http::StatusCode;
use cardplan_server::app::plugins;
use cardplan_server::store::AdminStore;
use common::web::{access, all, block, owner_get, web_server_with};
use common::{SESSION, Server, follow};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

fn card(id: i64, code: &str, kind: &str, state: &str, extra: Value) -> String {
    let fields = json!({
        "code": {"_v": 1, "value": code},
        "plan": {"_v": 1, "project_id": 1, "plan_id": 1, "lane": "pay", "phase": "mvp"},
        "type": {"_v": 1, "name": kind},
        "workflow": {"_v": 1, "state": state},
        "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": []},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
    });
    format!("({id}, 'Title {code}', json_patch('{fields}', '{extra}'))")
}

fn links(items: &[(i64, &str)]) -> Value {
    let items = items
        .iter()
        .map(|(to, kind)| json!({"to": to, "kind": kind}));
    json!({"items": items.collect::<Vec<_>>()})
}

/// Plan p1, lane `pay`, phase `mvp`:
///
/// - A1 is done. A2, in review and claimed, starts after A1 and finishes after the
///   decisions B1 (not taken) and B3 (taken); it has every role, a custom field, a PR, a
///   reserved number and the cycle w52, and is under A4.
/// - A4 waits on A2 and has the children A2, A5 (done) and Z1 (archived).
/// - A7 is deferred, A8 merged into A1, C1 the owner's and ready, E1 in progress.
///
/// X1, in p2, starts after A2.
async fn setup() -> Server {
    let s = web_server_with(Some(access()), plugins::enabled()).await;
    for ty in ["code", "op"] {
        follow(&s, 1, ty, "deferrable-pr").await;
    }
    follow(&s, 1, "decide", "deferrable-decide").await;
    let under = |id: i64| json!({"_v": 1, "parent": id});
    let rows = [
        card(1, "A1", "code", "done", json!({})),
        card(
            2,
            "A2",
            "code",
            "review",
            json!({
                "workflow": {"note": "see <b>it</b>", "pr": 31, "claim_hash": "h",
                    "claimed_at": "2026-12-20T01:02:03.000Z"},
                "links": links(&[(1, "start"), (3, "finish"), (6, "finish")]),
                "hierarchy": under(4),
                "cycle": {"_v": 1, "key": "w52"},
                "extra": {"_v": 1, "title_en": "Card payment", "summary": "Pay & go", "source": "meeting",
                    "refs": ["https://example.com/a", "page 4", "javascript:alert(1)"], "done_when": "No double charge",
                    "settled": ["keep no card number"], "asks": ["which mailbox?"],
                    "model": "m1", "size": "two days", "prompt": "Start with the form.",
                    "risk": "high", "services": ["api", "web"], "hidden": null},
            }),
        ),
        card(3, "B1", "decide", "todo", json!({})),
        card(
            4,
            "A4",
            "code",
            "todo",
            json!({"links": links(&[(2, "start")])}),
        ),
        card(5, "A5", "code", "done", json!({"hierarchy": under(4)})),
        card(
            6,
            "B3",
            "decide",
            "done",
            json!({"workflow": {"note": "Keep it 15 minutes"}}),
        ),
        card(
            7,
            "A7",
            "code",
            "deferred",
            json!({"workflow": {"note": "later"}}),
        ),
        card(
            8,
            "A8",
            "code",
            "done",
            json!({"lifecycle": {"merged_into": 1}}),
        ),
        card(9, "C1", "op", "todo", json!({})),
        card(
            10,
            "Z1",
            "code",
            "todo",
            json!({"hierarchy": under(4), "lifecycle": {"archived_at": "2026-12-11T00:00:00.000Z"}}),
        ),
        card(
            11,
            "X1",
            "code",
            "todo",
            json!({"plan": {"plan_id": 2}, "links": links(&[(2, "start")])}),
        ),
        card(12, "E1", "code", "doing", json!({})),
        card(13, "F1", "code", "bogus", json!({})),
    ];
    for statement in [
        "DELETE FROM card".to_owned(),
        "UPDATE project SET repo = 'demo/shop' WHERE id = 1".to_owned(),
        r#"UPDATE schema_def SET body = '{"types": {
             "code": {"schemas": ["extra"], "handled_by": "session", "modules": ["cycle", "hierarchy"]},
             "op": {"schemas": []}, "decide": {"schemas": []}}}' WHERE name = 'type'"#
            .to_owned(),
        r#"UPDATE schema_def SET body = '{"properties": {
             "title_en": {"type": "string", "x-role": "title_en"},
             "summary": {"type": "string", "x-role": "summary"},
             "source": {"type": "string", "x-role": "source"},
             "refs": {"type": "array", "items": {"type": "string"}, "x-role": "refs"},
             "done_when": {"type": "string", "x-role": "done_when"},
             "settled": {"type": "array", "items": {"type": "string"}, "x-role": "settled"},
             "asks": {"type": "array", "items": {"type": "string"}, "x-role": "asks"},
             "model": {"type": "string", "x-role": "model"},
             "size": {"type": "string", "x-role": "effort"},
             "prompt": {"type": "string", "x-role": "prompt"},
             "risk": {"type": "string", "title": "Risk"},
             "services": {"type": "array", "items": {"type": "string"}},
             "hidden": {"type": "string"}}}' WHERE name = 'extra'"#
            .to_owned(),
        "UPDATE plan SET title = 'Shop' WHERE id = 1".to_owned(),
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES (1, 'pay', 'Paying', NULL, 0)"
            .to_owned(),
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES (1, 'mvp', 'First', NULL, 0)"
            .to_owned(),
        "INSERT INTO card_group (id, dimension, key, title, ord) VALUES (1, 'cycle', 'w52', 'Week 52', 0)"
            .to_owned(),
        format!("INSERT INTO card (id, title, fields) VALUES {}", rows.join(", ")),
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, card_id, superseded_by) VALUES
           (2, 1, 2, 'Title B3', 'Keep it 15 minutes', '2026-12-16T09:00:00.000Z', 6, NULL),
           (1, 1, 1, 'Title B3', 'Keep it an hour', '2026-12-15T09:00:00.000Z', 6, 2)"
            .to_owned(),
        "INSERT INTO reservation (namespace, value, value_key, card_id, reserved_at)
           VALUES ('test', 'T-14', 'T-14', 2, 't')"
            .to_owned(),
        "INSERT INTO event (write_id, project_id, plan_id, card_id, kind, actor, token_id, via, from_state, to_state, note, pr_number, created_at) VALUES
           ('w0', 1, 1, 2, 'content', 'owner', 1, 'cli', NULL, 'todo', NULL, NULL, '2026-12-08T01:15:00.000Z'),
           ('w1', 1, 1, 2, 'status', 'session-pay', 9, 'cli', 'todo', 'doing', 'start', NULL, '2026-12-20T01:02:03.000Z'),
           ('w2', 1, 1, 2, 'status', 'session-pay', 9, 'cli', 'doing', 'review', NULL, 31, '2026-12-20T05:00:00.000Z'),
           ('w3', 1, 1, 2, 'reservation', 'session-pay', 9, 'cli', NULL, NULL, NULL, NULL, '2026-12-20T05:01:00.000Z')"
            .to_owned(),
    ] {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    let parent = |_: &_| vec!["hierarchy.parent".to_owned()];
    s.store.rebuild_index(&parent).await.unwrap();
    s
}

async fn page(s: &Server, code: &str) -> String {
    let page = owner_get(&s.router, &format!("/cards/demo/{code}")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    page.body
}

/// The box named `name`, up to its end.
fn section<'a>(html: &'a str, name: &str) -> &'a str {
    let at = block(html, "data-box", name);
    &at[..at.find("</section>").unwrap()]
}

/// The workflow's steps as `(label, how it stands)`.
fn steps(html: &str) -> Vec<(&str, &str)> {
    let list = &html[html.find(r#"class="steps""#).unwrap()..];
    let list = &list[..list.find("</ol>").unwrap()];
    let items = list.split("<li ").skip(1);
    items
        .map(|item| {
            let label = item.split("<span>").nth(1).unwrap();
            let label = &label[..label.find("</span>").unwrap()];
            (label, all(item, "data-step")[0])
        })
        .collect()
}

fn next(html: &str) -> &str {
    let at = &html[html.find("下一步：").unwrap()..];
    &at[..at.find("</p>").unwrap()]
}

#[tokio::test]
async fn the_page_shows_what_the_card_says_by_role() {
    let s = setup().await;
    let html = page(&s, "A2").await;
    for shown in [
        "Title A2",
        "Card payment",
        "Paying",
        r#"href="/plans/demo/p1""#,
    ] {
        assert!(html.contains(shown), "{shown}");
    }
    let summary = section(&html, "summary");
    assert!(summary.contains("Pay &#38; go") && summary.contains("來自：meeting"));
    assert!(section(&html, "done_when").contains("No double charge"));
    assert!(section(&html, "asks").contains("which mailbox?"));
    assert!(section(&html, "settled").contains("keep no card number"));
    let refs = section(&html, "refs");
    assert!(refs.contains(r#"<a href="https://example.com/a">"#) && refs.contains("page 4"));
    assert_eq!(refs.matches("<a ").count(), 1, "{refs}");
    // Fields with no role show by title, or name; one without a value does not show.
    let other = section(&html, "other");
    assert!(other.contains("Risk") && other.contains("high"), "{other}");
    assert!(other.contains("services") && other.contains("api、web"));
    assert!(
        !other.contains("hidden") && !other.contains("m1"),
        "{other}"
    );
    let now = section(&html, "now");
    for shown in [
        "m1",
        "two days",
        "First",
        "Week 52",
        "test T-14",
        "session",
        r#"<a href="https://github.com/demo/shop/pull/31">#31</a>"#,
        "see &#60;b&#62;it&#60;/b&#62;",
    ] {
        assert!(now.contains(shown), "{shown}: {now}");
    }
}

#[tokio::test]
async fn a_card_without_data_shows_no_empty_boxes() {
    let s = setup().await;
    let html = page(&s, "C1").await;
    assert_eq!(all(&html, "data-box"), ["now", "events"]);
    let now = section(&html, "now");
    assert!(now.contains("可以開") && !now.contains("模型") && !now.contains("認領"));
    assert!(html.contains("還沒有事件。"));
}

#[tokio::test]
async fn a_claim_says_who_holds_the_card_and_since_when() {
    let s = setup().await;
    s.sql(
        "UPDATE card SET fields = json_set(fields, '$.workflow.claimed_at',
           strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-3 hours', '-5 minutes')) WHERE id = 2",
    )
    .await;
    let html = page(&s, "A2").await;
    assert!(section(&html, "now").contains("3 小時"), "{html}");
    let html = {
        s.sql(
            "UPDATE card SET fields = json_set(fields, '$.workflow.claimed_at', '2026-12-20T01:02:03.000Z') WHERE id = 2",
        )
        .await;
        page(&s, "A2").await
    };
    let now = section(&html, "now");
    assert!(
        now.contains("session-pay") && now.contains("2026-12-20 01:02 UTC"),
        "{now}"
    );
    // The hash of the claim never shows.
    assert!(!html.contains("claim_hash"));
}

#[tokio::test]
async fn the_steps_and_the_next_move_follow_the_card_s_workflow() {
    let s = setup().await;
    let html = page(&s, "A2").await;
    assert_eq!(
        steps(&html),
        [
            ("還沒開", "past"),
            ("進行中", "past"),
            ("審查中", "now"),
            ("完成", "ahead")
        ]
    );
    // B1 is not decided, so the card cannot be done.
    assert_eq!(
        next(&html),
        "下一步：可以移到「進行中」。移到「完成」還差 B1 的決定。"
    );
    s.sql("UPDATE card SET fields = json_remove(fields, '$.links.items[1]') WHERE id = 2")
        .await;
    assert_eq!(
        next(&page(&s, "A2").await),
        "下一步：可以移到「進行中」或「完成」。"
    );
    assert_eq!(
        next(&page(&s, "E1").await),
        "下一步：可以移到「審查中」（要附 PR 編號）。"
    );
    assert_eq!(
        next(&page(&s, "A4").await),
        "下一步：可以移到「延後」。等 A2 完成，才能移到「進行中」。"
    );
    assert_eq!(next(&page(&s, "A1").await), "下一步：已經完成。");
    let parked = page(&s, "A7").await;
    assert_eq!(steps(&parked)[0], ("延後", "now"));
    assert_eq!(steps(&parked).len(), 5);
    assert_eq!(next(&parked), "下一步：可以移到「還沒開」。");
    let merged = page(&s, "A8").await;
    assert_eq!(steps(&merged), [("已併入 A1", "end")]);
    assert_eq!(next(&merged), "下一步：已併入 A1，不再更動。");
    let archived = page(&s, "Z1").await;
    assert_eq!(next(&archived), "下一步：已封存，不再更動。");
    assert!(archived.contains("已封存</span>"));
    // A state its workflow lacks.
    let odd = page(&s, "F1").await;
    assert_eq!(steps(&odd)[0], ("bogus", "now"));
    assert!(next(&odd).contains("無法判斷"), "{}", next(&odd));
}

#[tokio::test]
async fn a_decision_card_needs_its_note_to_be_done() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'review') WHERE id = 3")
        .await;
    assert_eq!(
        next(&page(&s, "B1").await),
        "下一步：可以移到「進行中」或「完成」（要附備註）。"
    );
    // Also while a gate holds the move back.
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 13, "kind": "finish"}]}')) WHERE id = 3"#,
    )
    .await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'todo') WHERE id = 13")
        .await;
    assert_eq!(
        next(&page(&s, "B1").await),
        "下一步：可以移到「進行中」。移到「完成」（要附備註）還差 F1 完成。"
    );
}

#[tokio::test]
async fn a_decided_card_shows_its_decision_that_stands() {
    let s = setup().await;
    let html = page(&s, "B3").await;
    let decision = section(&html, "decision");
    assert!(decision.contains("Keep it 15 minutes") && decision.contains("第 2 項"));
    assert!(decision.contains("2026-12-16 09:00 UTC"), "{decision}");
    assert!(!html.contains("Keep it an hour"));
    assert!(!all(&page(&s, "B1").await, "data-box").contains(&"decision"));
}

#[tokio::test]
async fn the_cards_around_it_say_where_they_stand() {
    let s = setup().await;
    let html = page(&s, "A2").await;
    let near = |name: &str| all(section(&html, name), "data-near");
    assert_eq!(near("starts"), ["A1"]);
    assert_eq!(near("finishes"), ["B1", "B3"]);
    let finishes = section(&html, "finishes");
    let (open, met) = finishes.split_at(finishes.find(r#"data-near="B3""#).unwrap());
    assert!(
        open.contains("還沒決定") && met.contains("已有決定"),
        "{finishes}"
    );
    // A card of another plan too.
    assert_eq!(near("blocks"), ["A4", "X1"]);
    assert!(section(&html, "blocks").contains("等這張完成才能開"));
    // One that started all the same shows where it stands.
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'doing') WHERE id = 11")
        .await;
    let started = page(&s, "A2").await;
    let started = section(&started, "blocks")
        .split(r#"data-near="X1""#)
        .nth(1);
    assert!(started.unwrap().contains("進行中"));
    assert_eq!(near("parent"), ["A4"]);
    assert!(section(&html, "parent").contains("等 A2 完成"));
    // An archived child is left out, as on the board.
    let parent = page(&s, "A4").await;
    let children = section(&parent, "children");
    assert_eq!(all(children, "data-near"), ["A2", "A5"]);
    assert!(children.contains("子卡（1/2 完成）"), "{children}");
    assert!(section(&page(&s, "B1").await, "blocks").contains("等這張決定才能完成"));
    // A child of a card of another plan shows there.
    s.sql("UPDATE card SET fields = json_set(fields, '$.hierarchy.parent', 11) WHERE id = 5")
        .await;
    s.sql("UPDATE card_index SET value = '11' WHERE card_id = 5 AND path = 'hierarchy.parent'")
        .await;
    assert!(section(&page(&s, "X1").await, "children").contains(r#"data-near="A5""#));
}

#[tokio::test]
async fn a_plan_without_the_plugins_shows_nothing_of_them() {
    let s = setup().await;
    s.sql(
        "UPDATE schema_def SET body = json_remove(body, '$.types.code.modules') WHERE name = 'type'",
    )
    .await;
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    for code in ["A2", "A4"] {
        let html = page(&s, code).await;
        for gone in ["子卡", "父卡", "衝刺", "w52"] {
            assert!(!html.contains(gone), "{code}: {gone}");
        }
    }
}

#[tokio::test]
async fn events_show_newest_first_with_the_states_labels() {
    let s = setup().await;
    let html = page(&s, "A2").await;
    let events = section(&html, "events");
    let order: Vec<usize> = ["預留編號", "進行中 → 審查中", "還沒開 → 進行中", "建立卡片"]
        .iter()
        .map(|t| events.find(t).unwrap_or_else(|| panic!("{t}: {events}")))
        .collect();
    assert!(order.is_sorted(), "{events}");
    assert!(events.contains("PR #31") && events.contains("2026-12-20 05:00 UTC"));
}

#[tokio::test]
async fn the_opening_prompt_is_the_one_the_api_composes() {
    let s = setup().await;
    let html = page(&s, "A2").await;
    let (_, _, prompt) = s.get_raw("/api/v1/cards/demo/A2/prompt", &s.owner).await;
    let prompt = String::from_utf8(prompt).unwrap();
    let at = &html[html.find("<pre").unwrap()..];
    let shown = &at[at.find('>').unwrap() + 1..at.find("</pre>").unwrap()];
    let plain = shown
        .replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#38;", "&");
    assert!(prompt.contains("Start with the form."), "{prompt}");
    assert_eq!(plain, prompt);
    assert!(html.contains(r#"<script src="/static/card.js" defer></script>"#));
    // Not offered for a card that no write can move: its own state is bad, or a link names no card.
    s.sql("UPDATE card SET fields = json_set(fields, '$.extra', json('{\"prompt\": \"Go\"}')) WHERE id IN (12, 13)")
        .await;
    assert!(page(&s, "E1").await.contains("<pre"));
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 999, "kind": "start"}]}')) WHERE id = 12"#,
    )
    .await;
    for code in ["E1", "F1"] {
        assert!(!page(&s, code).await.contains("<pre"), "{code}");
    }
    // Also when a card it waited on has bad data.
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links',
             json('{"_v": 1, "items": [{"to": 13, "kind": "start"}]}')) WHERE id = 5"#,
    )
    .await;
    // Nor for one that is closed or archived.
    for code in ["A1", "A5", "A8", "Z1"] {
        assert!(!page(&s, code).await.contains("<pre"), "{code}");
    }
}

#[tokio::test]
async fn an_unknown_card_is_not_found() {
    let s = setup().await;
    for uri in ["/cards/demo/NO1", "/cards/none/A1", "/cards/%FF/A1"] {
        let page = owner_get(&s.router, uri).await;
        assert_eq!(page.status, StatusCode::NOT_FOUND, "{uri}");
        assert!(page.body.contains("找不到這一頁"));
    }
}

#[tokio::test]
async fn a_claim_older_than_the_events_shown_keeps_its_holder() {
    let s = setup().await;
    s.sql(
        "INSERT INTO event (write_id, project_id, plan_id, card_id, kind, actor, token_id, via, from_state, to_state, note, created_at)
           WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25)
           SELECT 'n' || i, 1, 1, 2, 'status', 'other', 9, 'cli', 'review', 'review',
                  CASE WHEN i > 1 THEN 'step <i>' || i END, '2026-12-21T00:00:00.000Z' FROM n",
    )
    .await;
    let html = page(&s, "A2").await;
    assert!(section(&html, "now").contains("session-pay"));
    // A write that stays in the state is no move.
    let events = section(&html, "events");
    assert_eq!(events.matches("加上備註").count(), 20);
    assert!(!events.contains("→") && events.contains("step &#60;i&#62;25"));
    // The note and PR the card keeps are not told again.
    s.sql(
        "INSERT INTO event (write_id, project_id, plan_id, card_id, kind, actor, token_id, via, from_state, to_state, note, pr_number, created_at) VALUES
           ('m', 1, 1, 2, 'status', 'other', 9, 'cli', 'review', 'review', 'step <i>25', 32, '2026-12-21T01:00:00.000Z')",
    )
    .await;
    let latest = async || {
        let html = page(&s, "A2").await;
        let events = section(&html, "events");
        events.split("</li>").next().unwrap().to_owned()
    };
    let shown = latest().await;
    assert!(
        shown.contains("更新狀態資料") && shown.contains("PR #32"),
        "{shown}"
    );
    assert!(!shown.contains("step"), "{shown}");
    // Nor after an event that carries neither.
    for (values, want) in [
        ("'content', NULL, NULL, NULL, NULL", "更新內容"),
        (
            "'status', 'review', 'review', 'step <i>25', 32",
            "更新狀態資料",
        ),
        ("'link', NULL, NULL, NULL, NULL", "更動連結"),
        ("'status', 'review', 'review', '', 32", "清掉備註"),
        (
            "'status', 'review', 'review', '', NULL",
            "更新狀態資料，拿掉 PR",
        ),
    ] {
        let event = format!(
            "INSERT INTO event (write_id, project_id, plan_id, card_id, kind, from_state, to_state, note, pr_number, actor, token_id, via, created_at)
               VALUES ('v{want}', 1, 1, 2, {values}, 'other', 9, 'cli', '2026-12-21T02:00:00.000Z')"
        );
        sqlx::query(AssertSqlSafe(event))
            .execute(s.store.pool())
            .await
            .unwrap();
        let shown = latest().await;
        assert!(shown.contains(want), "{want}: {shown}");
        assert!(!shown.contains("#32") && !shown.contains("step"), "{shown}");
        assert!(!shown.contains(r#"class="note""#), "{shown}");
    }
    // A PR put back shows again; a workflow edit's move in between tells nothing of it.
    s.sql(
        r#"INSERT INTO event (write_id, project_id, plan_id, card_id, kind, from_state, to_state, note, pr_number, payload, actor, token_id, via, created_at) VALUES
             ('x1', 1, 1, 2, 'status', 'review', 'review', '', 32, NULL, 'other', 9, 'cli', 't'),
             ('x2', 1, 1, 2, 'status', 'doing', 'review', NULL, NULL, '{"op": "state_map"}', 'other', 9, 'cli', 't'),
             ('x3', 1, 1, 2, 'status', 'review', 'review', '', 32, NULL, 'other', 9, 'cli', 't'),
             ('x4', 1, 1, 2, 'content', NULL, NULL, NULL, NULL, '{"op": "archive"}', 'other', 9, 'cli', 't')"#,
    )
    .await;
    let html = page(&s, "A2").await;
    let events: Vec<&str> = section(&html, "events").split("</li>").collect();
    assert!(events[0].contains("封存"), "{}", events[0]);
    assert!(!events[1].contains("#32") && !events[2].contains("拿掉"));
    assert!(events[3].contains("PR #32"), "{}", events[3]);
    s.sql("DELETE FROM event WHERE card_id = 2").await;
    assert!(section(&page(&s, "A2").await, "now").contains("找不到是誰認領"));
}

#[tokio::test]
async fn a_gate_with_bad_data_is_not_shown_as_met() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'bogus') WHERE id = 3")
        .await;
    let html = page(&s, "A2").await;
    let finishes = section(&html, "finishes");
    let gate = finishes.split(r#"data-near="B3""#).next().unwrap();
    assert!(
        gate.contains("無法判斷") && !gate.contains("已有決定"),
        "{gate}"
    );
    assert!(next(&html).contains("無法判斷"), "{}", next(&html));
    // A write on the card would fail, so it is not offered to start.
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'todo') WHERE id = 2")
        .await;
    let html = page(&s, "A2").await;
    let now = section(&html, "now");
    assert!(
        now.contains("無法判斷：還沒開") && !now.contains("可以開"),
        "{now}"
    );
    assert!(!html.contains("<pre"));
}

#[tokio::test]
async fn a_claim_made_through_the_api_names_its_holder() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'todo') WHERE id = 12")
        .await;
    let body = json!({"to": "doing", "ifVersion": {"workflow": 1}});
    let uri = "/api/v1/cards/demo/E1/status";
    let (status, out) = s
        .send("POST", uri, Some(SESSION), Some("c1"), Some(body))
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let html = page(&s, "E1").await;
    let now = section(&html, "now");
    assert!(
        now.contains("剛剛") && !now.contains("找不到是誰認領"),
        "{now}"
    );
}

#[tokio::test]
async fn moves_only_a_session_makes_say_so() {
    let s = setup().await;
    s.sql(
        "UPDATE workflow_transition SET owner_ok = 0, session_ok = 1
           WHERE from_key = 'todo' AND to_key = 'doing'",
    )
    .await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'todo') WHERE id = 12")
        .await;
    assert_eq!(
        next(&page(&s, "E1").await),
        "下一步：可以移到「延後」。session 可以移到「進行中」。"
    );
    assert_eq!(
        next(&page(&s, "A4").await),
        "下一步：可以移到「延後」。等 A2 完成，才能移到「進行中」。"
    );
    // A session never takes a card straight from open to done, or back.
    s.sql(
        "INSERT INTO workflow_transition (workflow_id, from_key, to_key, owner_ok)
           SELECT id, 'todo', 'done', 0 FROM workflow WHERE name = 'deferrable-pr'
           UNION ALL SELECT id, 'done', 'todo', 0 FROM workflow WHERE name = 'deferrable-pr'",
    )
    .await;
    assert_eq!(
        next(&page(&s, "E1").await),
        "下一步：可以移到「延後」。session 可以移到「進行中」。"
    );
    assert_eq!(next(&page(&s, "A5").await), "下一步：已經完成。");
}

#[tokio::test]
async fn a_card_that_no_longer_changes_is_not_offered_to_start() {
    let s = setup().await;
    assert!(section(&page(&s, "Z1").await, "now").contains("已封存"));
    s.sql("UPDATE plan SET status = 'archived' WHERE id = 1")
        .await;
    let html = page(&s, "A2").await;
    assert_eq!(next(&html), "下一步：計畫已封存，不再更動。");
    assert!(section(&html, "now").contains("計畫已封存"));
    assert!(!html.contains("<pre"));
}

#[tokio::test]
async fn the_opening_prompt_says_when_a_new_session_cannot_take_the_card() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.extra', json('{\"prompt\": \"Go\"}')) WHERE id IN (4, 7, 9, 12)")
        .await;
    s.sql(r#"UPDATE schema_def SET body = json_set(body, '$.types.op.schemas', json('["extra"]')) WHERE name = 'type'"#)
        .await;
    let waits = "現在還不能開工。";
    for (code, why) in [
        ("A4", Some(waits)),
        ("A7", Some(waits)),
        ("A2", Some("已有 session 認領，新的 session 不能接手。")),
        ("E1", Some("已經開始但沒有人認領，session 不能接手。")),
        ("C1", None),
    ] {
        let html = page(&s, code).await;
        assert!(html.contains("複製開場指令"), "{code}");
        let told = html.split_once("data-untaken>");
        let told = told.and_then(|(_, rest)| Some(rest.split_once("</span>")?.0));
        assert_eq!(told, why, "{code}");
    }
    // Only a session's own moves count: one the workflow leaves to it alone lets it start,
    // one left to the owner does not.
    let refuses = "照流程，session 不能開始這張卡。";
    for (rule, told) in [
        (
            "UPDATE workflow_transition SET owner_ok = 0, session_ok = 1
               WHERE from_key = 'todo' AND to_key = 'doing'",
            false,
        ),
        (
            "UPDATE workflow_transition SET owner_ok = 1, session_ok = 0
               WHERE from_key = 'todo' AND to_key = 'doing'",
            true,
        ),
    ] {
        s.sql(rule).await;
        let html = page(&s, "C1").await;
        assert_eq!(html.contains(refuses), told, "{rule}");
        assert_eq!(html.contains("data-untaken"), told, "{rule}");
    }
}

#[tokio::test]
async fn the_opening_prompt_says_when_a_field_must_be_filled_in_first() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.extra', json('{\"prompt\": \"Go\"}')) WHERE id = 9")
        .await;
    s.sql(r#"UPDATE schema_def SET body = json_set(body, '$.types.op.schemas', json('["extra"]')) WHERE name = 'type'"#)
        .await;
    for (rule, told) in [
        (
            r#"UPDATE workflow_state SET rules = '[{"rule": "require_field", "field": "extra.done_when"}]' WHERE key = 'doing'"#,
            true,
        ),
        // A session writes the note itself.
        (
            r#"UPDATE workflow_state SET rules = '[{"rule": "require_field", "field": "workflow.note"}]' WHERE key = 'doing'"#,
            false,
        ),
    ] {
        s.sql(rule).await;
        let html = page(&s, "C1").await;
        assert_eq!(
            html.contains("要先補上「下一步」列出的欄位"),
            told,
            "{rule}"
        );
        assert_eq!(html.contains("data-untaken"), told, "{rule}");
    }
}

#[tokio::test]
async fn a_card_done_one_way_did_not_pass_the_other() {
    let s = setup().await;
    s.sql(
        "INSERT INTO workflow_state (workflow_id, ord, key, label, class)
           SELECT id, 90, 'dropped', 'Dropped', 'done' FROM workflow WHERE name = 'deferrable-pr'",
    )
    .await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'dropped') WHERE id = 5")
        .await;
    let html = page(&s, "A5").await;
    let steps = &html[html.find("<ol class=\"steps\"").unwrap()..];
    let steps = &steps[..steps.find("</ol>").unwrap()];
    assert!(
        steps.contains("Dropped") && !steps.contains("完成"),
        "{steps}"
    );
}

#[tokio::test]
async fn a_card_taken_back_from_the_archive_says_where_it_went() {
    let s = setup().await;
    s.sql(
        r#"INSERT INTO event (write_id, project_id, plan_id, card_id, kind, actor, token_id, via, from_state, to_state, payload, created_at) VALUES
           ('u1', 1, 1, 2, 'content', 'owner', 9, 'cli', 'review', 'todo', '{"op": "unarchive"}', '2026-12-22T00:00:00.000Z')"#,
    )
    .await;
    let html = page(&s, "A2").await;
    let events = section(&html, "events");
    assert!(events.contains("取消封存，審查中 → 還沒開"), "{events}");
}

#[tokio::test]
async fn an_unclaimed_active_card_is_not_said_to_lack_only_a_gate() {
    let s = setup().await;
    s.sql(
        "UPDATE workflow_transition SET owner_ok = 0, session_ok = 1
           WHERE from_key = 'review' AND to_key = 'done'",
    )
    .await;
    assert!(next(&page(&s, "A2").await).contains("還差 B1 的決定"));
    s.sql("UPDATE card SET fields = json_remove(fields, '$.workflow.claimed_at', '$.workflow.claim_hash') WHERE id = 2")
        .await;
    let html = page(&s, "A2").await;
    let next = next(&html);
    assert!(!next.contains("還差"), "{next}");
}

#[tokio::test]
async fn an_empty_prompt_is_not_offered() {
    let s = setup().await;
    let (_, _, prompt) = s.get_raw("/api/v1/cards/demo/C1/prompt", &s.owner).await;
    assert!(prompt.trim_ascii().is_empty());
    assert!(!page(&s, "C1").await.contains("data-prompt"));
}

#[tokio::test]
async fn a_decision_reopened_says_so() {
    let s = setup().await;
    s.sql("UPDATE decision SET reopened_at = '2026-12-17T09:00:00.000Z' WHERE id = 2")
        .await;
    let html = page(&s, "B3").await;
    assert!(section(&html, "decision").contains("重新討論中"));
}
