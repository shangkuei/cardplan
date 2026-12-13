//! The inbox: listing the items not handled yet, and settling one (the owner's).

use super::status::{bug, field_invalid, field_refused, plan_archived, segment};
use super::token::{Caller, ReadScope};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, InboxRow, Outcome, ReadPlan, ReadStore, Reject,
    Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::error::FieldReason;
use serde_json::{Value, json};

/// The items not handled yet in the active plans the caller reads, newest write first
/// and the items of one write in its order: `{items:
/// [{id, kind, text, created_at, card: {ref, code, title}, plan, pr, note}]}`, where
/// `pr` is the card's pull request and `note` the note of the write that added the item.
pub async fn list<S: ReadStore>(store: &S, caller: &Caller) -> Result<Value, StoreError> {
    let items: Vec<Value> = store
        .inbox()
        .await?
        .iter()
        .filter(|row| match caller.read_scope(&row.project) {
            None => false,
            Some(ReadScope::All) => true,
            Some(ReadScope::Plans(plans)) => plans.contains(&row.plan),
        })
        .map(item_json)
        .collect();
    Ok(json!({ "items": items }))
}

fn item_json(row: &InboxRow) -> Value {
    json!({
        "id": row.id,
        "kind": row.kind,
        "text": row.text,
        "created_at": row.created_at,
        "card": {
            "ref": format!("{}/{}", row.project, row.code),
            "code": row.code,
            "title": row.title,
        },
        "plan": format!("{}/{}", row.project, row.plan),
        "pr": row.pr,
        "note": row.note,
    })
}

/// Settles the route's inbox item (owner): answers `{id, handled_at}`. An open item is
/// handled at the write's time with one `inbox` event; an item handled before answers
/// its stored time and writes no event. An item of an archived plan answers 422
/// `plan_archived`. The body is empty or `{}`.
pub async fn done<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &DoneLogic).await
}

/// An empty body or an empty object; anything else is `field_invalid`.
pub(super) fn parse(body: &[u8]) -> Result<(), Reject> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| field_invalid(""))?;
    let Value::Object(obj) = value else {
        return Err(field_invalid(""));
    };
    match obj.keys().next() {
        None => Ok(()),
        Some(key) => Err(field_refused(
            &format!("/{}", segment(key)),
            &FieldReason::Unknown,
        )),
    }
}

struct DoneLogic;

impl WriteLogic for DoneLogic {
    fn plan_reads(&self, _base: &Base, _request: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        // The store refuses sessions before it reads the item; this keeps the rule here too.
        if base.auth.scope == Scope::Session {
            return Err(Reject {
                status: 403,
                code: "out_of_scope".into(),
                detail: Value::Null,
            });
        }
        let Some(item) = base.inbox.as_ref() else {
            return Err(bug("an inbox write without its item"));
        };
        // An archived plan takes no card writes, settling its items included; its items
        // are not listed either.
        if base.plan_archived {
            return Err(plan_archived());
        }
        parse(&request.body)?;
        if let Some(handled_at) = &item.handled_at {
            // Already settled: not a conflict, and nothing to write but the receipt.
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response: json!({ "id": item.id, "handled_at": handled_at }),
                claim_hash: None,
            });
        }
        Ok(Decision {
            changes: vec![
                Change::HandleInbox { id: item.id },
                Change::Event(EventRow {
                    kind: "inbox".into(),
                    project_id: base.auth.project_id,
                    plan_id: Some(item.plan_id),
                    card: Some(CardRef::Id(item.card_id)),
                    payload: Some(json!({ "inbox": item.id })),
                    ..EventRow::default()
                }),
            ],
            status: 200,
            response: json!({ "id": item.id, "handled_at": base.auth.now }),
            claim_hash: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn the_body_is_empty_or_an_empty_object() {
        for ok in ["", "  \n", "{}", " { } "] {
            assert!(parse(ok.as_bytes()).is_ok(), "{ok:?}");
        }
        for bad in ["[]", "null", "{\"note\": 1}", "x"] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
