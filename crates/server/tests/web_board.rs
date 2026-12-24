//! The plan board `/plans/{project}/{plan}`: the plan's head, the cards that can start,
//! the lanes or state classes with their small cards, the filters each browser keeps, and
//! the milestones, decisions, findings and closed cards.
#![cfg(all(feature = "plugin-cycle", feature = "plugin-hierarchy"))]

mod common;

use axum::http::StatusCode;
use cardplan_server::app::plugins;
use cardplan_server::store::AdminStore;
use common::web::{Page, access, all, block, claims, fetch, jwt, owner_get, stat, web_server_with};
use common::{Server, follow};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

const BOARD: &str = "/plans/demo/p1";

/// One card's row: `extra` is merged into its fields.
fn card(id: i64, code: &str, kind: &str, state: &str, lane: Option<&str>, extra: Value) -> String {
    let fields = json!({
        "code": {"_v": 1, "value": code},
        "plan": {"_v": 1, "project_id": 1, "plan_id": 1, "lane": lane, "phase": "mvp"},
        "type": {"_v": 1, "name": kind},
        "workflow": {"_v": 1, "state": state},
        "lifecycle": {"_v": 1},
        "links": {"_v": 1, "items": []},
        "audit": {"updated_at": "2026-12-10T08:00:00.000Z"},
    });
    format!("({id}, 'Title {code}', json_patch('{fields}', '{extra}'))")
}

fn start(ids: &[i64]) -> Value {
    let links = ids.iter().map(|id| json!({"to": id, "kind": "start"}));
    json!({"items": links.collect::<Vec<_>>()})
}

/// Plan p1 with the lanes `order` and `pay` and the phases `mvp` and `v2`:
///
/// - `order`: A1 is done, A2 (after A1) in progress, A3 in review; A4 waits on A2 and has
///   the children A5 (waits on A2), A6 (done) and B4 (in `pay`, ready); A9 is ready under
///   A5; A7 is deferred to `v2`; A8 is merged into A5.
/// - `pay`: B1 is a decision to take, B2 waits on it, B5 is in a state its workflow lacks.
/// - in no lane: C1, which the owner does.
///
/// Z1 is archived. D1, in p2, waits on B1. A4 is in the cycle w01, B1 and A3 in w52.
async fn setup() -> Server {
    let s = web_server_with(Some(access()), plugins::enabled()).await;
    for ty in ["code", "op"] {
        follow(&s, 1, ty, "deferrable-pr").await;
    }
    follow(&s, 1, "decide", "deferrable-decide").await;
    let order = Some("order");
    let pay = Some("pay");
    let under = |id: i64| json!({"_v": 1, "parent": id});
    let cycle = |key: &str| json!({"_v": 1, "key": key});
    let rows = [
        card(1, "A1", "code", "done", order, json!({})),
        card(
            2,
            "A2",
            "code",
            "doing",
            order,
            json!({"links": start(&[1]), "workflow": {"note": "add <b>first</b>"}}),
        ),
        card(
            3,
            "A3",
            "code",
            "review",
            order,
            json!({"cycle": cycle("w52")}),
        ),
        card(
            4,
            "A4",
            "code",
            "todo",
            order,
            json!({"links": start(&[2]), "cycle": cycle("w01")}),
        ),
        card(
            5,
            "A5",
            "code",
            "todo",
            order,
            json!({"links": start(&[2]), "hierarchy": under(4)}),
        ),
        card(
            6,
            "A6",
            "code",
            "done",
            order,
            json!({"hierarchy": under(4), "workflow": {"note": "merged PR 27"}}),
        ),
        card(
            7,
            "A7",
            "code",
            "deferred",
            order,
            json!({"plan": {"phase": "v2"}, "workflow": {"note": "next version"}}),
        ),
        card(
            8,
            "A8",
            "code",
            "done",
            order,
            json!({"lifecycle": {"merged_into": 5}}),
        ),
        card(
            9,
            "B1",
            "decide",
            "todo",
            pay,
            json!({"cycle": cycle("w52")}),
        ),
        card(
            10,
            "B2",
            "code",
            "todo",
            pay,
            json!({"links": start(&[9]), "extra": {"_v": 1, "model": "m1", "size": "S"}}),
        ),
        card(
            11,
            "B4",
            "code",
            "todo",
            pay,
            json!({"hierarchy": under(4)}),
        ),
        card(12, "B5", "code", "bogus", pay, json!({})),
        card(13, "C1", "op", "todo", None, json!({})),
        card(
            14,
            "Z1",
            "code",
            "todo",
            order,
            json!({"lifecycle": {"archived_at": "2026-12-11T00:00:00.000Z"}}),
        ),
        card(
            15,
            "D1",
            "code",
            "todo",
            None,
            json!({"plan": {"plan_id": 2}, "links": start(&[9])}),
        ),
        card(
            16,
            "A9",
            "code",
            "todo",
            order,
            json!({"hierarchy": under(5)}),
        ),
    ];
    for statement in [
        "DELETE FROM card".to_owned(),
        r#"UPDATE schema_def SET body = '{"types": {
             "code": {"schemas": ["extra"], "handled_by": "session", "modules": ["cycle", "hierarchy"]},
             "op": {"schemas": []},
             "decide": {"schemas": [], "modules": ["cycle"]}}}'
           WHERE name = 'type'"#
            .to_owned(),
        r#"UPDATE schema_def SET body = '{"properties": {
             "model": {"type": "string", "x-role": "model"},
             "size": {"type": "string", "x-role": "effort"}}}'
           WHERE name = 'extra'"#
            .to_owned(),
        "UPDATE plan SET title = 'Shop <one>', kicker = 'Tea', lede = 'Order & pay', revision = 'r3'
           WHERE id = 1"
            .to_owned(),
        "INSERT INTO plan_link (plan_id, ord, label, url) VALUES (1, 0, 'Menu', 'https://example.com/menu')"
            .to_owned(),
        "INSERT INTO lane (plan_id, key, title, note, ord) VALUES
           (1, 'order', 'Ordering', 'what guests see', 0), (1, 'pay', 'Paying', NULL, 1)"
            .to_owned(),
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES
           (1, 'mvp', 'First', NULL, 0), (1, 'v2', 'Second', NULL, 1)"
            .to_owned(),
        "INSERT INTO card_group (id, dimension, key, title, ord, starts_on, ends_on) VALUES
           (1, 'cycle', 'w52', 'Week 52', 0, '2026-12-21', '2026-12-27'),
           (2, 'cycle', 'w01', 'Week 1', 1, NULL, NULL),
           (3, 'cycle', 'w02', 'Week 2', 2, NULL, NULL)"
            .to_owned(),
        format!("INSERT INTO card (id, title, fields) VALUES {}", rows.join(", ")),
        "INSERT INTO milestone (id, plan_id, code, title, body, lane_key) VALUES
           (1, 1, 'M1', 'Card payment', NULL, 'pay'), (2, 1, 'M2', 'Menu shown', NULL, 'order'),
           (3, 1, 'M3', 'Open day', NULL, NULL)"
            .to_owned(),
        "INSERT INTO milestone_dep (milestone_id, card_id) VALUES (1, 9), (1, 10), (2, 1)".to_owned(),
        "INSERT INTO decision (id, plan_id, ord, title, body, decided_at, ref, card_id, reopened_at, superseded_by) VALUES
           (2, 1, 2, 'Pickup only', 'No <i>delivery</i>', '2026-12-08T18:00:00.000Z', 'meeting', NULL, NULL, NULL),
           (3, 1, 3, 'Prices', 'As in the shop', NULL, NULL, 1, '2026-12-09', NULL),
           (1, 1, 1, 'Old one', 'gone', '2026-12-01', NULL, NULL, NULL, 2)"
            .to_owned(),
        "INSERT INTO finding (id, plan_id, ord, item, result, said, card_id) VALUES
           (1, 1, 1, 'Scrolling', 'pass', 'smooth', 1), (2, 1, 2, 'Extras', 'fail', NULL, NULL),
           (3, 1, 3, 'Count', 'new', 'show it', 2)"
            .to_owned(),
    ] {
        sqlx::query(AssertSqlSafe(statement.clone()))
            .execute(s.store.pool())
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    s.store.rebuild_index(&|_| vec![]).await.unwrap();
    s
}

async fn board(s: &Server, query: &str) -> String {
    let page = owner_get(&s.router, &format!("{BOARD}{query}")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    page.body
}

/// The codes of the small cards in the column marked `attr="value"`, in order.
fn chips<'a>(html: &'a str, attr: &str, value: &str) -> Vec<&'a str> {
    all(block(html, attr, value), "data-chip")
}

fn chip<'a>(html: &'a str, code: &str) -> &'a str {
    let at = block(html, "data-chip", code);
    &at[..at.find("</a>").unwrap()]
}

#[tokio::test]
async fn the_head_shows_the_plan_and_the_listing_s_counts() {
    let s = setup().await;
    let html = board(&s, "").await;
    for shown in [
        "Shop &#60;one&#62;",
        "Tea",
        "Order &#38; pay",
        "r3",
        r#"href="https://example.com/menu""#,
    ] {
        assert!(html.contains(shown), "{shown}: {html}");
    }
    let (_, listing) = s.get("/api/v1/plans", &s.owner).await;
    let plans = listing["plans"].as_array().unwrap();
    let plan = plans
        .iter()
        .find(|p| p["slug"] == "p1" && p["project"] == "demo")
        .unwrap();
    for key in [
        "open",
        "ready",
        "to_decide",
        "wait",
        "doing",
        "later",
        "closed",
        "done",
        "merged",
        "unknown",
    ] {
        assert_eq!(
            stat(&html, key),
            plan["stats"][key].as_u64().unwrap(),
            "{key}"
        );
    }
    assert_eq!(stat(&html, "unknown"), 1);
}

#[tokio::test]
async fn the_cards_that_can_start_are_this_plan_s_part_of_next() {
    let s = setup().await;
    let html = board(&s, "").await;
    let (_, next) = s.get("/api/v1/next", &s.owner).await;
    let of = |who: &str| -> Vec<String> {
        let cards = next["cards"].as_array().unwrap().iter();
        cards
            .filter(|c| c["plan"] == "demo/p1" && c["who"] == who)
            .map(|c| c["ref"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(of("you"), ["demo/B1", "demo/C1"]);
    assert_eq!(of("agent"), ["demo/A9", "demo/B4"]);
    for who in ["you", "agent"] {
        assert_eq!(all(block(&html, "data-who", who), "data-card"), of(who));
    }
}

#[tokio::test]
async fn lanes_hold_the_cards_not_closed_with_children_under_their_parent() {
    let s = setup().await;
    let html = board(&s, "").await;
    assert_eq!(all(&html, "data-lane"), ["order", "pay", ""]);
    // In progress, then what can start or waits, then deferred. A6 is closed and shows only
    // under its parent; A9 follows its own parent there.
    assert_eq!(
        chips(&html, "data-lane", "order"),
        ["A2", "A3", "A4", "B4", "A5", "A9", "A6", "A7"]
    );
    assert_eq!(chips(&html, "data-lane", "pay"), ["B1", "B2", "B5"]);
    assert_eq!(chips(&html, "data-lane", ""), ["C1"]);
    // Four cards are under A4, and A9 names its parent, which is not A4.
    assert_eq!(all(&html, "data-under"), ["A4", "A4", "A4", "A4"]);
    assert!(chip(&html, "A9").contains("屬於 A5 Title A5"));
    assert!(!chip(&html, "A5").contains("屬於"));
    assert!(chip(&html, "A4").contains("子卡 1/3 完成"));
    // B4's own lane says where it is, and still counts it.
    let pay = block(&html, "data-lane", "pay");
    assert!(pay.contains("B4 Title B4，收在 A4 下面"), "{pay}");
    assert!(pay.contains("已關 0、進行中 0，共 4 張"), "{pay}");
    let order = block(&html, "data-lane", "order");
    assert!(order.contains("已關 3、進行中 2，共 9 張"), "{order}");
    assert!(order.contains("what guests see"));
}

#[tokio::test]
async fn a_small_card_says_what_it_waits_on_unlocks_and_is() {
    let s = setup().await;
    let html = board(&s, "").await;
    let a2 = chip(&html, "A2");
    assert!(a2.contains(r#"href="/cards/demo/A2""#), "{a2}");
    assert!(a2.contains(r#"data-class="active""#), "{a2}");
    assert!(a2.contains("add &#60;b&#62;first"), "{a2}");
    assert!(a2.contains("完成後可開 A4、A5"), "{a2}");
    // The state's label comes from the card's workflow.
    let label: String = sqlx::query_scalar(
        "SELECT ws.label FROM workflow_state ws JOIN workflow w ON w.id = ws.workflow_id
          WHERE w.name = 'deferrable-pr' AND ws.key = 'review'",
    )
    .fetch_one(s.store.pool())
    .await
    .unwrap();
    assert!(chip(&html, "A3").contains(&label));
    assert!(chip(&html, "A4").contains("等 A2 完成"));
    assert!(chip(&html, "B4").contains("可以開"));
    let b1 = chip(&html, "B1");
    assert!(b1.contains("待決定"), "{b1}");
    // D1 is in another plan of the project.
    assert!(b1.contains("完成後可開 B2、D1"), "{b1}");
    let b2 = chip(&html, "B2");
    assert!(b2.contains("First · code · m1 · S"), "{b2}");
    assert!(chip(&html, "B5").contains("無法判斷"));
    let a7 = chip(&html, "A7");
    assert!(
        a7.contains(r#"data-class="parked""#) && a7.contains("next version"),
        "{a7}"
    );
    assert!(chip(&html, "A3").contains("Week 52"));
    assert!(!html.contains("Z1"), "archived cards are left out");
}

#[tokio::test]
async fn milestones_decisions_findings_and_closed_cards_show() {
    let s = setup().await;
    let html = board(&s, "").await;
    let pay = block(&html, "data-lane", "pay");
    assert!(
        pay.contains("Card payment") && pay.contains("等 B1、B2 完成"),
        "{pay}"
    );
    let order = block(&html, "data-lane", "order");
    assert!(
        order.contains("Menu shown") && order.contains("已達成"),
        "{order}"
    );
    // Nothing says yet what this one takes.
    let none = block(&html, "data-lane", "");
    assert!(none.contains("Open day") && none.contains("還沒列出要等的卡片"));
    assert!(!none.contains("已達成"), "{none}");
    assert_eq!(all(&html, "data-decision"), ["2", "3"]);
    let two = block(&html, "data-decision", "2");
    assert!(
        two.contains("No &#60;i&#62;delivery") && two.contains("2026-12-08 18:00 UTC 決定"),
        "{two}"
    );
    assert!(
        two.contains("meeting") && !two.contains("重新討論中"),
        "{two}"
    );
    let three = block(&html, "data-decision", "3");
    assert!(
        three.contains(r#"<a href="/cards/demo/A1">來自 A1</a>"#),
        "{three}"
    );
    assert!(three.contains("重新討論中"), "{three}");
    assert_eq!(all(&html, "data-finding"), ["1", "2", "3"]);
    for (ord, shown) in [("1", "通過"), ("2", "沒過"), ("3", "新想法")] {
        assert!(block(&html, "data-finding", ord).contains(shown));
    }
    let found = block(&html, "data-finding", "3");
    assert!(found.contains(r#"href="/cards/demo/A2""#));
    assert!(found.contains("Count") && found.contains("show it"));
    assert_eq!(all(&html, "data-closed"), ["A1", "A6", "A8"]);
    assert!(block(&html, "data-closed", "A6").contains("merged PR 27"));
    assert!(block(&html, "data-closed", "A8").contains("已併入 A5"));
}

#[tokio::test]
async fn a_milestone_says_which_card_it_waits_on_is_archived() {
    let s = setup().await;
    s.sql(
        "UPDATE card SET fields = json_set(fields, '$.lifecycle.archived_at', '2026-12-11T00:00:00.000Z')
         WHERE id = 10",
    )
    .await;
    let html = board(&s, "").await;
    let pay = block(&html, "data-lane", "pay");
    assert!(pay.contains("等 B1、B2（已封存） 完成"), "{pay}");
}

#[tokio::test]
async fn a_deferred_card_shows_what_it_unlocks() {
    let s = setup().await;
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items', json('[{"to": 7, "kind": "start"}]'))
           WHERE id = 10"#,
    )
    .await;
    let html = board(&s, "").await;
    let deferred = chip(&html, "A7");
    assert!(deferred.contains("完成後可開 B2"), "{deferred}");
}

#[tokio::test]
async fn the_state_view_has_a_column_for_each_class_and_nests_nothing() {
    let s = setup().await;
    let html = board(&s, "?by=state").await;
    assert_eq!(
        all(&html, "data-column"),
        ["open", "active", "parked", "done", "unknown"]
    );
    assert_eq!(
        chips(&html, "data-column", "open"),
        ["B1", "B4", "C1", "A9", "A4", "A5", "B2"]
    );
    assert_eq!(chips(&html, "data-column", "active"), ["A2", "A3"]);
    assert_eq!(chips(&html, "data-column", "parked"), ["A7"]);
    assert_eq!(chips(&html, "data-column", "done"), ["A1", "A6", "A8"]);
    assert_eq!(chips(&html, "data-column", "unknown"), ["B5"]);
    assert!(all(&html, "data-under").is_empty());
    assert!(chip(&html, "A5").contains("屬於 A4 Title A4"));
    assert!(chip(&html, "A8").contains("已併入 A5"));
    // Hiding the deferred cards hides their column.
    let html = board(&s, "?by=state&hide=1").await;
    assert!(!all(&html, "data-column").contains(&"parked"));
}

#[tokio::test]
async fn filters_go_by_the_state_of_a_card_whose_readiness_is_unknown() {
    let s = setup().await;
    // B5's state has no class, so nobody can say whether what starts after it is ready.
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.links.items', json('[{"to": 12, "kind": "start"}]'))
           WHERE id IN (2, 7)"#,
    )
    .await;
    for by in ["lane", "state"] {
        let html = board(&s, &format!("?by={by}&hide=1")).await;
        assert!(!all(&html, "data-chip").contains(&"A7"), "{by}");
        let html = board(&s, &format!("?by={by}&show=doing")).await;
        let mut shown = all(&html, "data-chip");
        shown.sort_unstable();
        assert_eq!(shown, ["A2", "A3"], "{by}");
    }
}

#[tokio::test]
async fn the_counts_and_the_cards_that_can_start_ignore_the_filters() {
    let s = setup().await;
    let whole = board(&s, "").await;
    let html = board(&s, "?by=state&show=doing&who=agent&hide=1").await;
    for key in [
        "open",
        "ready",
        "to_decide",
        "wait",
        "doing",
        "later",
        "closed",
    ] {
        assert_eq!(stat(&html, key), stat(&whole, key), "{key}");
    }
    assert_eq!(all(&html, "data-card"), all(&whole, "data-card"));
    for list in ["data-closed", "data-decision", "data-finding"] {
        assert_eq!(all(&html, list), all(&whole, list), "{list}");
    }
}

#[tokio::test]
async fn filters_keep_the_cards_that_match_all_of_them() {
    let s = setup().await;
    for (query, codes) in [
        ("?show=ready", vec!["A9", "B4", "C1"]),
        ("?show=doing", vec!["A2", "A3"]),
        ("?show=decide", vec!["B1"]),
        ("?who=you", vec!["B1", "C1"]),
        ("?who=agent&show=ready", vec!["A9", "B4"]),
        ("?phase=v2", vec!["A7"]),
        ("?cycle=w52", vec!["A3", "B1"]),
        ("?phase=v2&hide=1", vec![]),
        // A value the plan does not have, or no longer has, filters nothing out.
        (
            "?phase=gone&cycle=w02&show=x&who=y&by=z",
            vec![
                "A2", "A3", "A4", "B4", "A5", "A9", "A6", "A7", "B1", "B2", "B5", "C1",
            ],
        ),
    ] {
        let html = board(&s, query).await;
        assert_eq!(all(&html, "data-chip"), codes, "{query}");
    }
    // Only cycles the plan's cards are in are offered.
    let html = board(&s, "").await;
    let cycle = &html[html.find(r#"name="cycle""#).unwrap()..];
    let cycle = &cycle[..cycle.find("</select>").unwrap()];
    assert_eq!(all(cycle, "value"), ["", "w52", "w01"]);
    assert!(cycle.contains("Week 52（12/21–12/27）"), "{cycle}");
}

#[tokio::test]
async fn a_child_whose_parent_is_not_shown_stays_in_its_own_lane() {
    let s = setup().await;
    // The filter hides A4 and A5.
    let html = board(&s, "?show=ready").await;
    assert_eq!(chips(&html, "data-lane", "pay"), ["B4"]);
    assert!(chip(&html, "B4").contains("屬於 A4 Title A4"));
    assert!(!html.contains("收在"));
    // A closed parent is not on the board either.
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'done') WHERE id = 4")
        .await;
    let html = board(&s, "").await;
    assert_eq!(chips(&html, "data-lane", "pay"), ["B1", "B4", "B2", "B5"]);
    assert_eq!(all(&html, "data-under"), ["A5"]);
}

#[tokio::test]
async fn a_parent_in_another_plan_or_archived_is_named_only() {
    let s = setup().await;
    // B4 goes under D1, a card of p2, and A6 under Z1, which is archived.
    s.sql(
        "UPDATE card SET fields = json_set(fields, '$.hierarchy.parent',
           CASE id WHEN 11 THEN 15 ELSE 14 END, '$.workflow.state', 'todo') WHERE id IN (6, 11)",
    )
    .await;
    let html = board(&s, "").await;
    assert!(chips(&html, "data-lane", "pay").contains(&"B4"));
    assert!(chip(&html, "B4").contains("屬於 D1 Title D1"));
    assert!(chip(&html, "A6").contains("屬於 Z1 Title Z1"));
    assert_eq!(all(&html, "data-under"), ["A4", "A4"]);
}

#[tokio::test]
async fn children_in_another_plan_count_until_it_is_archived() {
    let s = setup().await;
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.hierarchy', json('{"_v": 1, "parent": 4}'))
           WHERE id = 15"#,
    )
    .await;
    assert!(chip(&board(&s, "").await, "A4").contains("子卡 1/4 完成"));
    s.sql("UPDATE plan SET status = 'archived' WHERE id = 2")
        .await;
    assert!(chip(&board(&s, "").await, "A4").contains("子卡 1/3 完成"));
}

#[tokio::test]
async fn a_done_card_that_shows_under_its_parent_keeps_its_own_children() {
    let s = setup().await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.workflow.state', 'done') WHERE id = 5")
        .await;
    let html = board(&s, "").await;
    assert_eq!(
        chips(&html, "data-lane", "order"),
        ["A2", "A3", "A4", "B4", "A5", "A9", "A6", "A7"]
    );
    assert!(chip(&html, "A9").contains("屬於 A5 Title A5"));
}

#[tokio::test]
async fn cards_whose_parents_make_a_loop_still_show() {
    let s = setup().await;
    s.sql(
        r#"UPDATE card SET fields = json_set(fields, '$.hierarchy', json('{"_v": 1, "parent": 16}'))
           WHERE id = 5"#,
    )
    .await;
    let html = board(&s, "").await;
    let mut codes = chips(&html, "data-lane", "order");
    codes.sort_unstable();
    assert_eq!(codes, ["A2", "A3", "A4", "A5", "A6", "A7", "A9", "B4"]);
}

#[tokio::test]
async fn a_plan_without_the_plugins_shows_nothing_of_them() {
    let s = setup().await;
    s.sql(
        r#"UPDATE schema_def SET body = json_remove(body, '$.types.code.modules', '$.types.decide.modules')
           WHERE name = 'type'"#,
    )
    .await;
    let html = board(&s, "").await;
    for gone in ["子卡", "屬於", "收在", "Week", r#"name="cycle""#, "衝刺"] {
        assert!(!html.contains(gone), "{gone}");
    }
}

async fn with_cookie(s: &Server, uri: &str, cookie: &str) -> Page {
    let token = jwt(&claims());
    let headers = [
        ("cf-access-jwt-assertion", token.as_str()),
        ("cookie", cookie),
    ];
    fetch(&s.router, uri, &headers).await
}

#[tokio::test]
async fn the_browser_keeps_the_last_choice_for_each_plan() {
    let s = setup().await;
    let page = owner_get(&s.router, &format!("{BOARD}?by=state&show=&who=you")).await;
    let set = page.headers["set-cookie"].to_str().unwrap().to_owned();
    for part in [
        "Path=/plans/demo/p1",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
        "Max-Age=",
    ] {
        assert!(set.contains(part), "{part}: {set}");
    }
    let cookie = format!("other=1; {}", set.split(';').next().unwrap());
    let kept = with_cookie(&s, BOARD, &cookie).await;
    assert_eq!(all(&kept.body, "data-chip"), ["B1", "C1"]);
    assert!(!all(&kept.body, "data-column").is_empty());
    // Opening the page changes nothing the browser keeps.
    assert!(!kept.headers.contains_key("set-cookie"));
    // A choice in the address wins, and an empty one clears the filter.
    let cleared = with_cookie(&s, &format!("{BOARD}?by=lane&show=&who="), &cookie).await;
    assert_eq!(all(&cleared.body, "data-chip").len(), 12);
    // A cookie that is not one of ours filters nothing.
    let junk = with_cookie(&s, BOARD, "board=%ff%zz&&==").await;
    assert_eq!(junk.status, StatusCode::OK);
    assert_eq!(all(&junk.body, "data-chip").len(), 12);
}

#[tokio::test]
async fn a_phase_key_of_any_characters_survives_the_cookie() {
    let s = setup().await;
    s.sql(
        "INSERT INTO phase (plan_id, key, title, note, ord) VALUES (1, '第;1&=%', 'Odd', NULL, 2)",
    )
    .await;
    s.sql("UPDATE card SET fields = json_set(fields, '$.plan.phase', '第;1&=%') WHERE id = 2")
        .await;
    let page = owner_get(&s.router, &format!("{BOARD}?phase=%E7%AC%AC%3B1%26%3D%25")).await;
    assert_eq!(all(&page.body, "data-chip"), ["A2"]);
    let set = page.headers["set-cookie"].to_str().unwrap();
    let kept = with_cookie(&s, BOARD, set.split(';').next().unwrap()).await;
    assert_eq!(all(&kept.body, "data-chip"), ["A2"]);
}

#[tokio::test]
async fn a_child_in_a_plan_with_the_plugin_is_not_counted_in_one_without_it() {
    let s = setup().await;
    for statement in [
        "INSERT INTO schema_def (project_id, plan_id, name, body, updated_at)
           SELECT 1, 2, name, body, updated_at FROM schema_def
           WHERE name = 'type' AND project_id = 1 AND plan_id IS NULL",
        r#"UPDATE schema_def SET body = json_remove(body, '$.types.code.modules', '$.types.decide.modules')
           WHERE name = 'type' AND plan_id IS NULL"#,
        r#"UPDATE card SET fields = json_set(fields, '$.hierarchy', json('{"_v": 1, "parent": 4}'))
           WHERE id = 15"#,
    ] {
        s.sql(statement).await;
    }
    assert!(!board(&s, "").await.contains("子卡"));
}

#[tokio::test]
async fn an_archived_plan_shows_its_board_without_cards_to_start() {
    let s = setup().await;
    s.sql("UPDATE plan SET status = 'archived' WHERE id = 1")
        .await;
    let html = board(&s, "").await;
    assert!(html.contains("已封存"));
    assert!(all(&html, "data-card").is_empty());
    assert_eq!(all(&html, "data-chip").len(), 12);
}

#[tokio::test]
async fn an_unknown_plan_is_not_found() {
    let s = setup().await;
    for uri in ["/plans/demo/none", "/plans/none/p1", "/plans/%FF/p1"] {
        let page = owner_get(&s.router, uri).await;
        assert_eq!(page.status, StatusCode::NOT_FOUND, "{uri}");
        assert!(page.body.contains("找不到這一頁"));
    }
}

#[tokio::test]
async fn a_plan_with_nothing_in_it_shows() {
    let s = setup().await;
    let page = owner_get(&s.router, "/plans/other/x").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(all(&page.body, "data-chip").is_empty());
    assert!(!page.body.contains("progressbar"));
    for section in ["decisions-h", "findings-h"] {
        assert!(!page.body.contains(section), "{section}");
    }
}

#[tokio::test]
async fn the_page_may_run_only_the_server_s_own_script() {
    let s = setup().await;
    let page = owner_get(&s.router, BOARD).await;
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("default-src 'none'") && policy.contains("script-src 'self'"));
    assert!(
        page.body
            .contains(r#"<script src="/static/board.js" defer></script>"#)
    );
    let script = owner_get(&s.router, "/static/board.js").await;
    assert_eq!(script.status, StatusCode::OK);
    assert!(script.content_type.starts_with("text/javascript"));
}
