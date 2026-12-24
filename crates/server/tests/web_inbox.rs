//! The inbox page `/inbox`: what sessions left for the owner in active plans, newest first,
//! each with its card, where it came from and how to settle it.

mod common;

use axum::http::StatusCode;
use common::Server;
use common::web::{access, all, block, owner_get, stat, web_server};
use serde_json::json;

/// Items of A1 (p1, with PR 31) and B1 (p2): 1 and 2 of one write, 3 newer, 4 handled, 5
/// of an archived plan.
async fn setup() -> Server {
    let s = web_server(Some(access())).await;
    for sql in [
        "UPDATE project SET repo = 'demo/shop' WHERE id = 1",
        "UPDATE plan SET title = 'Shop <1>' WHERE id = 1",
        "UPDATE card SET fields = json_set(fields, '$.workflow.pr', 31) WHERE id = 1",
        "INSERT INTO plan (id, project_id, slug, title, workflow_id, status, created_at, updated_at)
           VALUES (4, 1, 'p3', 'P3', 1, 'archived', 't', 't')",
        "INSERT INTO card (id, title, fields)
           SELECT 12, 'Old', json_set(fields, '$.plan.plan_id', 4, '$.code.value', 'C1') FROM card WHERE id = 1",
        "INSERT INTO event (id, write_id, seq, kind, project_id, plan_id, card_id, note, actor, via, created_at) VALUES
           (1, 'w1', 0, 'status', 1, 1, 1, 'PR <b>open</b>', 'sess', 'api', '2026-12-11T01:00:00.000Z'),
           (2, 'w2', 0, 'status', 1, 2, 2, NULL, 'sess', 'api', '2026-12-12T01:00:00.000Z')",
        "INSERT INTO inbox_item (id, card_id, event_id, seq, kind, text, created_at, handled_at) VALUES
           (1, 1, 1, 0, 'todo', 'check <i>it</i>', '2026-12-11T01:00:00.000Z', NULL),
           (2, 1, 1, 1, 'ask', 'which one?', '2026-12-11T01:00:00.000Z', NULL),
           (3, 2, 2, 0, 'todo', 'line one
line two', '2026-12-12T01:00:00.000Z', NULL),
           (4, 1, 1, 2, 'todo', 'settled', '2026-12-11T01:00:00.000Z', '2026-12-11T02:00:00.000Z'),
           (5, 12, 1, 3, 'todo', 'archived plan', '2026-12-11T01:00:00.000Z', NULL)",
    ] {
        s.sql(sql).await;
    }
    s
}

async fn page(s: &Server) -> String {
    let page = owner_get(&s.router, "/inbox").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    page.body
}

/// The item `id`, up to its end.
fn item<'a>(html: &'a str, id: &str) -> &'a str {
    let at = block(html, "data-item", id);
    &at[..at.find("</li>").unwrap()]
}

#[tokio::test]
async fn the_items_not_handled_show_newest_first() {
    let s = setup().await;
    let html = page(&s).await;
    assert_eq!(all(&html, "data-item"), ["3", "1", "2"]);
    assert_eq!((stat(&html, "ask"), stat(&html, "todo")), (1, 2));
}

#[tokio::test]
async fn an_item_says_what_it_asks_and_where_it_came_from() {
    let s = setup().await;
    let html = page(&s).await;
    let first = item(&html, "1");
    for shown in [
        "要你動手",
        "check &#60;i&#62;it&#60;/i&#62;",
        "2026-12-11 01:00 UTC",
        r#"<a href="/cards/demo/A1">"#,
        r#"<a href="/plans/demo/p1">Shop &#60;1&#62;</a>"#,
        r#"<a href="https://github.com/demo/shop/pull/31">PR #31</a>"#,
        "PR &#60;b&#62;open&#60;/b&#62;",
        "<code>cardplan inbox done 1</code>",
    ] {
        assert!(first.contains(shown), "{shown}: {first}");
    }
    assert!(item(&html, "2").contains("要你回答"));
    // Neither a PR nor a note.
    let other = item(&html, "3");
    assert!(other.contains("line one\nline two") && other.contains(r#"class="ask long""#));
    assert!(
        !other.contains("PR #") && !other.contains("備註"),
        "{other}"
    );
}

#[tokio::test]
async fn a_pr_of_a_project_without_a_repository_is_plain_text() {
    let s = setup().await;
    s.sql("UPDATE project SET repo = NULL").await;
    let html = page(&s).await;
    let first = item(&html, "1");
    assert!(
        first.contains("PR #31") && !first.contains("/pull/"),
        "{first}"
    );
}

#[tokio::test]
async fn an_item_of_another_project_goes_by_its_own_plan_and_repository() {
    let s = setup().await;
    for sql in [
        "UPDATE project SET repo = 'other/site' WHERE id = 2",
        "UPDATE plan SET slug = 'p1', title = 'Site' WHERE project_id = 2",
        "INSERT INTO card (id, title, fields)
           SELECT 20, 'Else', json_set(c.fields, '$.plan.project_id', 2, '$.plan.plan_id', p.id)
             FROM card c, plan p WHERE c.id = 1 AND p.project_id = 2",
        "INSERT INTO inbox_item (id, card_id, event_id, seq, kind, text, created_at)
           VALUES (6, 20, 1, 4, 'ask', 'other', '2026-12-11T01:00:00.000Z')",
    ] {
        s.sql(sql).await;
    }
    let html = page(&s).await;
    let other = item(&html, "6");
    for shown in [
        r#"<a href="/cards/other/A1">"#,
        r#"<a href="/plans/other/p1">Site</a>"#,
        r#"<a href="https://github.com/other/site/pull/31">"#,
    ] {
        assert!(other.contains(shown), "{shown}: {other}");
    }
    assert!(item(&html, "1").contains("github.com/demo/shop/"));
}

#[tokio::test]
async fn an_item_leaves_once_it_is_settled() {
    let s = setup().await;
    for id in [1, 2, 3] {
        let uri = format!("/api/v1/inbox/{id}/done");
        let key = format!("done-{id}");
        let (status, out) = s
            .send("POST", &uri, Some(&s.owner), Some(&key), Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert!(!all(&page(&s).await, "data-item").contains(&id.to_string().as_str()));
    }
    assert!(page(&s).await.contains("沒有等你處理的事。"));
}
