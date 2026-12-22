//! Reserved numbers: listing them, reserving one for a card and releasing one (the
//! owner's). A namespace is shared by every project; a number taken once, released or
//! not, is never issued again.

use super::inbox::parse as empty_body;
use super::project::{
    BLANK, ZWJ, ZWNJ, body, ignorable, invalid, tag, valid_slug, variation_selector,
};
use super::status::{bug, plan_archived};
use super::token::{Caller, ReadScope};
use super::write::App;
use crate::store::{
    Base, CardRef, Change, Decision, EventRow, NumberItem, Outcome, ReadPlan, ReadStore, Reject,
    ReservationRow, Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::card::valid_code;
use cardplan_core::reservation::normalize_key;
use serde_json::{Value, json};

/// The most characters a namespace holds.
pub const MAX_NAMESPACE_CHARS: usize = 32;

/// The most characters a number holds as written, after trimming.
pub const MAX_VALUE_CHARS: usize = 64;

/// Names the CLI reads as `reserve` subcommands, so no namespace takes them.
const SUBCOMMANDS: [&str; 3] = ["ls", "release", "help"];

/// A lowercase ASCII letter, then up to 31 lowercase ASCII letters, digits or `-`; not
/// `ls`, `release` or `help`, which the CLI reads as subcommands.
pub fn valid_namespace(namespace: &str) -> bool {
    if SUBCOMMANDS.contains(&namespace) {
        return false;
    }
    let mut chars = namespace.chars();
    // Bytes count as characters: every accepted character is ASCII.
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && namespace.len() <= MAX_NAMESPACE_CHARS
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A number as written, trimmed, with its comparison key: 1 to [`MAX_VALUE_CHARS`]
/// characters after trimming, none of them control, format or other characters that
/// show nothing on their own ([`ignorable`], joiners, variation selectors, tags, the
/// blank Braille pattern), at least one that is not whitespace, and a key that is
/// not empty, `.` or `..` (a release names the number in its path, where clients drop
/// those). `None` when it is refused.
pub fn number(value: &str) -> Option<(String, String)> {
    let value = value.trim();
    let hidden = |c: char| {
        c.is_control()
            || ignorable(c)
            || variation_selector(c)
            || tag(c)
            || matches!(c, ZWJ | ZWNJ | BLANK)
    };
    let shows = |c: char| !c.is_whitespace() && !hidden(c);
    if value.chars().count() > MAX_VALUE_CHARS
        || value.chars().any(hidden)
        || !value.chars().any(shows)
    {
        return None;
    }
    normalize_key(value)
        .filter(|key| key != "." && key != "..")
        .map(|key| (value.to_owned(), key))
}

/// The project slug and card code a reservation body names in `card`
/// (`PROJECT/CODE`), for routing; `None` when it names none.
pub fn card_route(body: &[u8]) -> Option<(String, String)> {
    let value: Value = serde_json::from_slice(body).ok()?;
    card_ref(value.get("card")?.as_str()?)
}

fn card_ref(text: &str) -> Option<(String, String)> {
    let (project, code) = text.split_once('/')?;
    (valid_slug(project) && valid_code(code)).then(|| (project.to_owned(), code.to_owned()))
}

/// The numbers on the cards of plans the caller reads, released ones included, by
/// namespace, then by when they were reserved and by number: `{items: [{namespace,
/// value, card, reserved_at, released_at}]}`, where `card` is `PROJECT/CODE`.
/// `namespace` and `card` keep only the numbers of that namespace or card; one that
/// could name none is `field_invalid` at `?namespace` or `?card`.
pub async fn list<S: ReadStore>(
    store: &S,
    caller: &Caller,
    namespace: Option<&str>,
    card: Option<&str>,
) -> Result<Result<Value, Reject>, StoreError> {
    if namespace.is_some_and(|n| !valid_namespace(n)) {
        return Ok(Err(invalid("?namespace", "not a namespace")));
    }
    let card = match card.map(card_ref) {
        None => None,
        Some(Some(card)) => Some(card),
        Some(None) => return Ok(Err(invalid("?card", "expected PROJECT/CODE"))),
    };
    let card = card.as_ref().map(|(p, c)| (p.as_str(), c.as_str()));
    let items: Vec<Value> = store
        .reservations(namespace, card)
        .await?
        .iter()
        .filter(|row| match caller.read_scope(&row.project) {
            None => false,
            Some(ReadScope::All) => true,
            Some(ReadScope::Plans(plans)) => plans.contains(&row.plan),
        })
        .map(row_json)
        .collect();
    Ok(Ok(json!({ "items": items })))
}

fn row_json(row: &ReservationRow) -> Value {
    json!({
        "namespace": row.namespace,
        "value": row.value,
        "card": format!("{}/{}", row.project, row.code),
        "reserved_at": row.reserved_at,
        "released_at": row.released_at,
    })
}

/// Reserves a number for a card (owner): the body is `{namespace, value, card}`, with
/// `card` as `PROJECT/CODE`. Answers 201 `{namespace, value, card, reserved_at,
/// released_at}` with the number as written (trimmed) and one `reservation` event. A
/// number its namespace holds already under the same key, live or released and on any
/// card of any project, is 409 `conflict` (`reservation_taken`). A card of an archived
/// plan answers 422 `plan_archived`, an archived card 422 `card_archived` and a merged
/// card 422 `card_merged`, in that order; their numbers can still be released.
pub async fn reserve<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &ReserveLogic).await
}

/// Releases the route's number (owner): answers `{namespace, value, card, reserved_at,
/// released_at}`. A live number is released at the write's time with one `reservation`
/// event; a number released before answers its stored time and writes no event. The
/// number stays taken. A card of an archived plan answers 422 `plan_archived`. The body
/// is empty or `{}`.
pub async fn release<S: WriteStore>(
    app: &App<S>,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &ReleaseLogic).await
}

/// 403 `out_of_scope`: only owners reserve and release numbers.
fn owners_only(base: &Base) -> Result<(), Reject> {
    if base.auth.scope == Scope::Session {
        return Err(Reject {
            status: 403,
            code: "out_of_scope".into(),
            detail: Value::Null,
        });
    }
    Ok(())
}

fn event(base: &Base, card: i64, plan: i64, what: &str, namespace: &str, value: &str) -> Change {
    Change::Event(EventRow {
        kind: "reservation".into(),
        project_id: base.auth.project_id,
        plan_id: Some(plan),
        card: Some(CardRef::Id(card)),
        payload: Some(json!({ what: {"namespace": namespace, "value": value} })),
        ..EventRow::default()
    })
}

struct ReserveLogic;

impl WriteLogic for ReserveLogic {
    fn plan_reads(&self, _base: &Base, _request: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        owners_only(base)?;
        const KEYS: [&str; 3] = ["namespace", "value", "card"];
        let Some((project, _)) = card_route(&request.body) else {
            body(request, &KEYS)?;
            return Err(invalid("/card", "expected PROJECT/CODE"));
        };
        // The route came from the same body, so the store found this card.
        let Some(card) = base.card.as_ref() else {
            return Err(bug("a reservation without its card"));
        };
        // The card's plan and its own marks are checked before the rest of the body is
        // read.
        if base.plan_archived {
            return Err(plan_archived());
        }
        let mark = if card.archived {
            Some("card_archived")
        } else if super::card::merged(card) {
            Some("card_merged")
        } else {
            None
        };
        if let Some(code) = mark {
            return Err(Reject {
                status: 422,
                code: code.into(),
                detail: Value::Null,
            });
        }
        let obj = body(request, &KEYS)?;
        let text = |key: &str| obj.get(key).and_then(Value::as_str);
        let Some(namespace) = text("namespace").filter(|n| valid_namespace(n)) else {
            return Err(invalid(
                "/namespace",
                "expected a lowercase letter, then lowercase letters, digits or -",
            ));
        };
        let Some((value, key)) = text("value").and_then(number) else {
            return Err(invalid("/value", "expected a number that shows"));
        };
        Ok(Decision {
            changes: vec![
                Change::Reserve {
                    card: card.id,
                    namespace: namespace.to_owned(),
                    value: value.clone(),
                    key,
                },
                event(base, card.id, card.plan_id, "reserved", namespace, &value),
            ],
            status: 201,
            response: json!({
                "namespace": namespace,
                "value": value,
                "card": format!("{project}/{}", card.code),
                "reserved_at": base.auth.now,
                "released_at": null,
            }),
            claim_hash: None,
        })
    }
}

fn item_json(item: &NumberItem, released_at: Option<&str>) -> Value {
    json!({
        "namespace": item.namespace,
        "value": item.value,
        "card": format!("{}/{}", item.project, item.code),
        "reserved_at": item.reserved_at,
        "released_at": released_at,
    })
}

struct ReleaseLogic;

impl WriteLogic for ReleaseLogic {
    fn plan_reads(&self, _base: &Base, _request: &WriteRequest) -> ReadPlan {
        ReadPlan::default()
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        let base = &snapshot.base;
        // The store refuses sessions before it reads the number; this keeps the rule here
        // too.
        owners_only(base)?;
        let Some(item) = base.reservation.as_ref() else {
            return Err(bug("a release without its number"));
        };
        if base.plan_archived {
            return Err(plan_archived());
        }
        empty_body(&request.body)?;
        if let Some(released_at) = &item.released_at {
            // Released already: not a conflict, and nothing to write but the receipt.
            return Ok(Decision {
                changes: vec![],
                status: 200,
                response: item_json(item, Some(released_at)),
                claim_hash: None,
            });
        }
        Ok(Decision {
            changes: vec![
                Change::Release {
                    namespace: item.namespace.clone(),
                    key: item.key.clone(),
                },
                event(
                    base,
                    item.card_id,
                    item.plan_id,
                    "released",
                    &item.namespace,
                    &item.value,
                ),
            ],
            status: 200,
            response: item_json(item, Some(&base.auth.now)),
            claim_hash: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces_are_lowercase_ascii_words() {
        for ok in ["test", "backlog", "device", "a", "hw-2", &"n".repeat(32)] {
            assert!(valid_namespace(ok), "{ok:?}");
        }
        for bad in [
            "",
            "Test",
            "1test",
            "-a",
            "a b",
            "a_b",
            "ä",
            // These would read as CLI subcommands.
            "ls",
            "release",
            "help",
            &"n".repeat(33),
        ] {
            assert!(!valid_namespace(bad), "{bad:?}");
        }
    }

    #[test]
    fn numbers_are_kept_as_written_and_trimmed() {
        assert_eq!(
            number(" Rx9-57\t"),
            Some(("Rx9-57".into(), "RX9-57".into()))
        );
        assert_eq!(
            number("Q1 TASK 46"),
            Some(("Q1 TASK 46".into(), "Q1TASK46".into()))
        );
        assert!(number("...").is_some());
        let longest = "編".repeat(MAX_VALUE_CHARS);
        assert!(number(&longest).is_some());
        for bad in [
            "",
            "  ",
            "T\u{7}1",
            "T\u{200b}1",
            "T\u{200d}1",
            "T\u{fe0f}1",
            "T\u{e0041}1",
            "T\u{180b}1",
            "\u{2800}",
            "\u{2800}\u{3000}",
            // A blank inside a number would make a look-alike of another.
            "Rx9\u{2800}57",
            "T\u{3164}1",
            "\u{3164}",
            // Dot segments, which clients drop from a release path.
            ".",
            " .. ",
            &"x".repeat(MAX_VALUE_CHARS + 1),
        ] {
            assert_eq!(number(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_card_is_named_by_project_and_code() {
        assert_eq!(
            card_route(br#"{"card": "demo/A1"}"#),
            Some(("demo".into(), "A1".into()))
        );
        for bad in [
            r#"{"card": "A1"}"#,
            r#"{"card": "demo/"}"#,
            r#"{"card": "demo/a1"}"#,
            r#"{"card": "/A1"}"#,
            r#"{"card": "demo/A1/x"}"#,
            r#"{"card": 1}"#,
            r#"{}"#,
            "x",
        ] {
            assert_eq!(card_route(bad.as_bytes()), None, "{bad}");
        }
    }
}
