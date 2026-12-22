//! The `database` shape: a page whose cards, statuses and shared opening text live in
//! its database collections `cards`, `status` and `meta`.

use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::{CardImport, Cx, DataField, DecisionImport, Doc, Kind, PlanImport, definition};
use crate::workflow::Workflow;

/// The source key of a card's merge target.
pub(super) const MERGED_INTO: &str = "mergedInto";

/// The card kinds the source uses: the type each becomes, the shared opening text it
/// starts with, and whether sessions handle it, with a pull request in review.
const KINDS: [(&str, &str, bool); 6] = [
    ("code", "preamble", true),
    ("op", "op_preamble", false),
    ("operator", "op_preamble", false),
    ("review", "preamble", false),
    ("decision", "preamble", false),
    ("docs", "preamble", false),
];

/// Card keys that go into the data schema.
const DATA: [DataField; 15] = [
    ("titleEn", "title_en", Kind::Text, Some("title_en")),
    ("brief", "brief", Kind::Text, Some("summary")),
    ("asks", "asks", Kind::TextList, Some("asks")),
    ("prompt", "prompt", Kind::Text, Some("prompt")),
    ("model", "model", Kind::Text, Some("model")),
    ("effort", "effort", Kind::Text, Some("effort")),
    ("plan", "detail_url", Kind::Text, None),
    ("planText", "detail_label", Kind::Text, None),
    ("priority", "priority", Kind::Text, None),
    // `decision` is a built-in name, so the field takes another.
    ("decision", "decision_text", Kind::Text, None),
    ("decision_zh", "decision_zh", Kind::Text, None),
    ("decisions", "decisions", Kind::Text, None),
    ("inventory", "inventory", Kind::Text, None),
    ("phase1_zh", "phase1_zh", Kind::Text, None),
    ("order", "order", Kind::Integer, None),
];

/// Card keys the import leaves out: the status lives in its own collection, and the
/// document carries the time the card was written.
const DROPPED: [&str; 2] = ["status", "updatedAt"];

/// Card keys the mapping reads itself.
const CORE: [&str; 6] = ["title", "kind", "category", "phase", "deps", MERGED_INTO];

/// Gives the types sessions handle a workflow that needs a PR, in the same states as the
/// rest. The type settings are the project's, so every plan gets it, with cards of the
/// type or not.
pub(super) fn follow_pr_workflow(plans: &mut [PlanImport]) {
    for (kind, _, session) in KINDS {
        if !session || !plans.iter().any(|p| has_type(p, kind)) {
            continue;
        }
        for plan in plans.iter_mut() {
            let types = &mut plan.workflows.types;
            types.insert(kind.to_owned(), Workflow::deferrable_pr());
        }
    }
}

fn has_type(plan: &PlanImport, kind: &str) -> bool {
    plan.cards.iter().any(|c| c.type_name == kind)
}

/// The type settings and the data schema definition.
pub(super) fn settings(schema: &str, plans: &[PlanImport]) -> (Value, Value) {
    let types: Map<String, Value> = KINDS
        .iter()
        .filter(|(kind, ..)| plans.iter().any(|p| has_type(p, kind)))
        .map(|(kind, preamble, session)| {
            let mut def = json!({"schemas": [schema], "preamble": preamble});
            if *session {
                def["handled_by"] = json!("session");
            }
            ((*kind).to_owned(), def)
        })
        .collect();
    (json!({ "types": types }), definition(&DATA))
}

/// The plan's decisions, shared opening texts and cards.
pub(super) fn plan(cx: &mut Cx, obj: &Map<String, Value>, at: &str, plan: &mut PlanImport) {
    decisions(cx, obj, at, plan);
    let path = format!("{at}/collections");
    let collections = match obj.get("collections") {
        Some(Value::Object(c)) => c,
        None | Some(Value::Null) => return cx.issue(&path, "required", None),
        Some(_) => return cx.issue(&path, "invalid", Some("an object".into())),
    };
    cx.keys(collections, &path, &["cards", "status", "meta"]);
    for (_, at, doc) in cx.docs(collections.get("meta"), &format!("{path}/meta")) {
        meta(cx, &at, &doc, plan);
    }
    let statuses = cx.docs(collections.get("status"), &format!("{path}/status"));
    let mut statuses: BTreeMap<String, (String, Doc<'_>)> = statuses
        .into_iter()
        .map(|(_, at, doc)| (doc.id.clone(), (at, doc)))
        .collect();
    let cards = cx.docs(collections.get("cards"), &format!("{path}/cards"));
    for (i, at, doc) in cards {
        let status = statuses.remove(&doc.id);
        if let Some(card) = card(cx, i, &at, &doc, status, &plan.slug) {
            plan.cards.push(card);
        }
    }
    // The page shows its cards by code; that order is the source order.
    plan.cards
        .sort_by(|a, b| code_order(&a.code).cmp(&code_order(&b.code)));
    for (n, card) in (1..).zip(plan.cards.iter_mut()) {
        card.order = n;
    }
    // A status whose card document is in this plan but did not map is not reported
    // again; a status for a card of another plan is.
    // When `cards` is given but is not a list, that is the issue; its statuses are
    // not reported again.
    let raw = match collections.get("cards") {
        None | Some(Value::Null) => Some(&[][..]),
        Some(v) => v.as_array().map(Vec::as_slice),
    };
    let here: BTreeSet<&str> = raw
        .into_iter()
        .flatten()
        .filter_map(|d| d.get("id")?.as_str())
        .collect();
    let leftover: Vec<_> = statuses
        .into_iter()
        .filter(|(code, _)| raw.is_some() && !here.contains(code.as_str()))
        .collect();
    for (code, (at, _)) in leftover {
        let detail = if cx.card_ids.contains(&code) {
            format!("a status for {code}, whose card is in another plan")
        } else {
            format!("a status for {code}, which has no card")
        };
        cx.issue(&format!("{at}/id"), "unknown_card", Some(detail));
    }
    let slug = plan.slug.clone();
    cx.near_duplicates(
        plan.cards.iter().map(|c| c.type_name.as_str()),
        &format!("{path}/cards"),
        &slug,
        "kind",
        &[("op", "operator")],
    );
    cx.near_duplicates(
        plan.cards.iter().filter_map(|c| c.lane.as_deref()),
        &format!("{path}/cards"),
        &slug,
        "category",
        &[],
    );
}

/// The decisions the export took from the page.
fn decisions(cx: &mut Cx, obj: &Map<String, Value>, at: &str, plan: &mut PlanImport) {
    let path = format!("{at}/decisions");
    let list = match obj.get("decisions") {
        None | Some(Value::Null) => return,
        Some(Value::Array(list)) => list,
        Some(_) => return cx.issue(&path, "invalid", Some("an array".into())),
    };
    for (i, d) in list.iter().enumerate() {
        let at = format!("{path}/{i}");
        let Some(d) = cx.object(d, &at) else { continue };
        cx.keys(d, &at, &["title", "body"]);
        let title = cx.required_string(d, &at, "title");
        let body = cx.required_string(d, &at, "body");
        if let (Some(title), Some(body)) = (title, body) {
            plan.decisions.push(DecisionImport { title, body });
        }
    }
}

/// `meta/common`: the shared opening texts.
fn meta(cx: &mut Cx, at: &str, doc: &Doc<'_>, plan: &mut PlanImport) {
    if doc.id != "common" {
        return cx.issue(&format!("{at}/id"), "unknown", Some(doc.id.clone()));
    }
    let data = format!("{at}/data");
    cx.keys(doc.data, &data, &["text", "opText", "schema", "updatedAt"]);
    plan.preamble = cx.string(doc.data, &data, "text");
    plan.op_preamble = cx.string(doc.data, &data, "opText");
    // The page's own `updatedAt` on its opening texts is not imported; any value.
    if let Some(text) = cx.string(doc.data, &data, "schema") {
        let slug = plan.slug.clone();
        cx.review(
            &format!("{data}/schema"),
            &slug,
            None,
            "dropped",
            format!("the page's card format note is not imported: {text:?}"),
        );
    }
}

/// One card document with its status document.
fn card(
    cx: &mut Cx,
    index: usize,
    at: &str,
    doc: &Doc<'_>,
    status: Option<(String, Doc<'_>)>,
    plan: &str,
) -> Option<CardImport> {
    let path = format!("{at}/data");
    let d = doc.data;
    let mut known: Vec<&str> = CORE.to_vec();
    known.extend(DATA.iter().map(|f| f.0));
    known.extend(DROPPED);
    cx.keys(d, &path, &known);
    let code = cx.code(Some(doc.id.clone()), &format!("{at}/id"));
    let title = cx.required_string(d, &path, "title");
    let kind = cx.required_string(d, &path, "kind");
    if let Some(k) = &kind
        && !KINDS.iter().any(|(name, ..)| name == k)
    {
        cx.issue(&format!("{path}/kind"), "unknown", Some(k.clone()));
    }
    let lane = cx.key(d, &path, "category");
    let phase = cx.key(d, &path, "phase");
    let deps = cx.deps(d, &path, plan, &doc.id);
    let merged_into = cx.string(d, &path, MERGED_INTO);
    let mut data = Map::new();
    for (key, name, kind, _) in DATA {
        if let Some(v) = cx.typed(d, &path, key, kind) {
            data.insert(name.to_owned(), v.clone());
        }
    }
    if let Some(url) = d.get("plan").and_then(Value::as_str)
        && !(url.starts_with("https://") || url.starts_with("http://"))
    {
        cx.review(
            &format!("{path}/plan"),
            plan,
            Some(&doc.id),
            "not_a_url",
            format!("plan is not a URL but goes into detail_url: {url:?}"),
        );
    }
    for key in DROPPED
        .iter()
        .filter(|k| d.get(**k).is_some_and(|v| !v.is_null()))
    {
        cx.review(
            &format!("{path}/{key}"),
            plan,
            Some(&doc.id),
            "dropped",
            format!("the card's own {key} is not imported: {}", d[*key]),
        );
    }
    let (state, note, at_time) = cx.status(
        status,
        &format!("{at}/id"),
        (format!("{at}/updatedAt"), doc.updated_at),
        plan,
        &doc.id,
    );
    Some(CardImport {
        code: code?,
        title: title?,
        type_name: kind?,
        lane,
        phase,
        order: 0,
        index,
        deps,
        merged_into,
        data,
        state,
        note,
        at: at_time,
    })
}

/// The order the page shows cards in, as a sort key: by the leading letters, then
/// codes whose rest is a number by that number (`S2` before `S10`), then the rest as
/// text after them.
fn code_order(code: &str) -> (&str, bool, u64, &str) {
    let at = code
        .find(|c: char| !c.is_ascii_uppercase())
        .unwrap_or(code.len());
    let (letters, rest) = code.split_at(at);
    let number = (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .then(|| rest.parse().ok())
        .flatten();
    (letters, number.is_none(), number.unwrap_or(0), code)
}
