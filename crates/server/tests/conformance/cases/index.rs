//! The derived index: what the store keeps is what the fields give, and a rebuild
//! changes nothing.

use crate::backend::Backend;
use crate::world::{World, code};
use axum::http::StatusCode;
use cardplan_server::store::{AdminStore, CardHead, IndexRow, ReadStore, Reads, index_rows};
use serde_json::json;

/// The x-indexed paths of a card in the demo fixture, as its type settings and `extra`
/// schema give them. The stored rows come from the server's own reading of the schemas,
/// so a server that read them differently fails the comparison below.
fn indexed(card: &CardHead) -> Vec<String> {
    if card.type_name == "code" {
        vec!["extra.model".into()]
    } else {
        vec![]
    }
}

/// Every card's stored index rows, by code, and the rows its fields give.
async fn index_and_fields<B: Backend>(
    w: &World<B>,
    codes: &[&str],
) -> (Vec<Vec<IndexRow>>, Vec<Vec<IndexRow>>) {
    let read = w.backend.store().read().await.unwrap();
    let (mut stored, mut computed) = (vec![], vec![]);
    for code_ in codes {
        let card = read.card("demo", code_).await.unwrap().unwrap();
        // Sorted here, so the case does not depend on how a store orders its rows.
        let mut rows = read.index_of(card.id).await.unwrap();
        rows.sort();
        stored.push(rows);
        let mut rows = index_rows(&card.fields, &indexed(&card));
        rows.sort();
        computed.push(rows);
    }
    (stored, computed)
}

/// After creates, edits, links and merges, each card's index equals the rows computed
/// from its fields, and a rebuild from the fields with the same x-indexed paths gives the
/// same rows.
pub async fn the_index_matches_the_fields_and_a_rebuild_from_them<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "D", "decide", &[]).await;
    w.add("p1", "T", "op", &[]).await;
    w.add("p1", "A", "code", &[("T", "start"), ("D", "finish")])
        .await;
    w.add("p1", "M", "op", &[("T", "start")]).await;
    let edit = json!({
        "fields": {"extra": {"model": "m1", "tag": "t"}, "plan": {"lane": "l1", "phase": "f2"}},
        "ifVersion": {"extra": 0, "plan": 1},
    });
    w.ok(w.edit("A", "e1", edit)).await;
    let merge =
        json!({"fields": {"lifecycle": {"merged_into": "T"}}, "ifVersion": {"lifecycle": 1}});
    w.ok(w.edit("M", "m1", merge)).await;
    let codes = ["D", "T", "A", "M"];
    let (stored, computed) = index_and_fields(&w, &codes).await;
    assert_eq!(stored, computed);
    assert!(
        stored[2]
            .iter()
            .any(|r| r.path == "extra.model" && r.value == "m1"),
        "{:?}",
        stored[2]
    );
    assert!(
        stored[3].iter().any(|r| r.path == "lifecycle.merged_into"),
        "{:?}",
        stored[3]
    );

    // A rebuild rewrites the rows: one without the x-indexed paths drops them, and one
    // with them brings back what the writes stored.
    w.backend.store().rebuild_index(&|_| vec![]).await.unwrap();
    let (without, _) = index_and_fields(&w, &codes).await;
    assert!(
        !without[2].iter().any(|r| r.path == "extra.model"),
        "{:?}",
        without[2]
    );
    w.backend.store().rebuild_index(&indexed).await.unwrap();
    let (rebuilt, _) = index_and_fields(&w, &codes).await;
    assert_eq!(rebuilt, stored);
}

/// A field marked x-indexed after cards already hold values is filtered by on those
/// cards right away.
pub async fn a_field_indexed_later_finds_the_cards_that_hold_it<B: Backend>() {
    let w = World::<B>::demo().await;
    w.add("p1", "A", "code", &[]).await;
    w.add("p1", "B", "code", &[]).await;
    let edit = json!({"fields": {"extra": {"tag": "blue"}}, "ifVersion": {"extra": 0}});
    w.ok(w.edit("A", "e1", edit)).await;
    let filter = "/api/v1/plans/demo/p1/cards?f.extra.tag=blue";
    let before = w.get(filter).await;
    assert_eq!(
        (before.0, code(&before)),
        (StatusCode::BAD_REQUEST, "field_not_indexed"),
        "{}",
        before.1
    );
    let extra = json!({"properties": {
        "model": {"type": "string", "x-indexed": true},
        "tag": {"type": "string", "x-indexed": true},
    }});
    w.ok(w.put_schema("extra", "e2", extra, 1)).await;
    let found = w.ok(w.get(filter)).await;
    let codes: Vec<_> = found["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].clone())
        .collect();
    assert_eq!(codes, [json!("A")]);
}
