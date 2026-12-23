//! Adding a card to a plan: the core decision run inside the store's transaction.

use super::hooks::{add_inbox, decisions_of, groups_of, reads_decisions, reads_groups, writer_of};
use super::project::valid_title;
use super::refs;
use super::schema::undefined_refusal;
use super::status::{
    Refs, bug, data_schemas, end_of, error_detail, field_invalid, field_refused, indexed_paths,
    plan_archived, refused_at, segment, types_of, workflows_of,
};
use super::write::App;
use crate::store::{
    Base, CardHead, CardRef, Change, Decision, EventRow, Outcome, ReadPlan, Reject, SchemaRow,
    Scope, Snapshot, StoreError, WriteLogic, WriteRequest, WriteStore,
};
use cardplan_core::content::{self, ContentError, CreateInput, CreateRequest};
use cardplan_core::error::FieldReason;
use cardplan_core::module::{LinkGraph, Operation, PlanSettings, Registry};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The longest card code.
const MAX_CODE_CHARS: usize = 16;

/// Adds a card to the route's plan: body `{code, title, fields?}`, where `fields` holds
/// `plan`, `type`, `links` (targets as codes of the project) and the data schemas the
/// type applies. Answers 201 `{code, versions}`.
pub async fn create<S: WriteStore>(
    app: &App<S>,
    registry: &Registry,
    request: &WriteRequest,
) -> Result<Outcome, StoreError> {
    app.write(request, &CreateLogic { registry }).await
}

/// A request body as sent, link targets still codes.
struct Body {
    code: String,
    title: String,
    fields: Map<String, Value>,
}

/// An uppercase letter, then up to 15 uppercase letters or digits.
pub(super) fn valid_code(code: &str) -> bool {
    let mut chars = code.chars();
    // Bytes count as characters: every accepted character is ASCII.
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && code.len() <= MAX_CODE_CHARS
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Parses the body. Unknown keys and wrong types are `field_invalid` at their path.
fn parse(body: &[u8]) -> Result<Body, Reject> {
    let value: Value = serde_json::from_slice(body).map_err(|_| field_invalid(""))?;
    let Value::Object(mut obj) = value else {
        return Err(field_invalid(""));
    };
    if let Some(key) = obj
        .keys()
        .find(|k| !["code", "title", "fields"].contains(&k.as_str()))
    {
        return Err(field_refused(
            &format!("/{}", segment(key)),
            &FieldReason::Unknown,
        ));
    }
    let code = match obj.remove("code") {
        None => return Err(field_refused("/code", &FieldReason::Required)),
        Some(Value::String(c)) if valid_code(&c) => c,
        Some(_) => {
            return Err(refused_at(
                "/code",
                json!({"reason": "invalid", "expected": "A-Z first, then A-Z or 0-9, 1 to 16 characters"}),
            ));
        }
    };
    let title = match obj.remove("title") {
        None => return Err(field_refused("/title", &FieldReason::Required)),
        Some(Value::String(t)) if valid_title(&t) => t.trim().to_owned(),
        Some(_) => {
            return Err(refused_at(
                "/title",
                json!({"reason": "invalid", "expected": "1 to 200 characters that show and hide nothing"}),
            ));
        }
    };
    let fields = match obj.remove("fields") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(f)) => f,
        Some(_) => return Err(field_invalid("/fields")),
    };
    Ok(Body {
        code,
        title,
        fields,
    })
}

/// The link targets of the body by item, as codes. A `to` that is not a string is
/// `field_invalid` at its path: targets are codes, never ids. Items without `to` are left
/// for the core to refuse.
pub(super) fn target_codes(fields: &Map<String, Value>) -> Result<Vec<(usize, String)>, Reject> {
    let items = fields
        .get("links")
        .and_then(|l| l.get("items"))
        .and_then(Value::as_array);
    let mut codes = Vec::new();
    for (i, item) in items.into_iter().flatten().enumerate() {
        match item.get("to") {
            None => {}
            Some(Value::String(code)) => codes.push((i, code.clone())),
            Some(_) => return Err(field_invalid(&format!("/fields/links/items/{i}/to"))),
        }
    }
    Ok(codes)
}

/// The type the body names, if it names one as text.
fn type_name(fields: &Map<String, Value>) -> Option<&str> {
    fields.get("type")?.get("name")?.as_str()
}

struct CreateLogic<'a> {
    registry: &'a Registry,
}

impl CreateLogic<'_> {
    fn decide_inner(
        &self,
        snapshot: &Snapshot,
        request: &WriteRequest,
    ) -> Result<Result<Decision, Reject>, String> {
        let base = &snapshot.base;
        let project_id = base
            .auth
            .project_id
            .ok_or("a card write without a project")?;
        let plan_id = base.plan.ok_or("a card write without a plan")?;
        // Only the owner writes content; a session learns nothing about the body.
        if base.auth.scope == Scope::Session {
            return Ok(Err(Reject {
                status: 403,
                code: "out_of_scope".into(),
                detail: Value::Null,
            }));
        }
        if base.plan_archived {
            return Ok(Err(plan_archived()));
        }
        let mut body = match parse(&request.body) {
            Ok(body) => body,
            Err(reject) => return Ok(Err(reject)),
        };
        // Link targets: codes of the project become ids, once, here.
        let mut targets = Vec::new();
        let codes = match target_codes(&body.fields) {
            Ok(codes) => codes,
            Err(reject) => return Ok(Err(reject)),
        };
        for (i, code) in codes {
            let Some(card) = snapshot.cards.iter().find(|c| c.code == code) else {
                return Ok(Err(field_invalid(&format!("/fields/links/items/{i}/to"))));
            };
            body.fields["links"]["items"][i]["to"] = Value::from(card.id);
            if !targets.iter().any(|t: &CardHead| t.id == card.id) {
                targets.push(card.clone());
            }
        }
        let id_of = |code: &str| {
            let card = snapshot.cards.iter().find(|c| c.code == code);
            card.map(|c| c.id)
        };
        if let Err(path) = refs::to_ids(self.registry, &mut body.fields, id_of) {
            return Ok(Err(field_invalid(&path)));
        }
        let rows: Vec<&SchemaRow> = base.schemas.iter().chain(&snapshot.schemas).collect();
        let workflows = workflows_of(snapshot)?;
        let types = types_of(&rows, Some(plan_id))?;
        let ty = type_name(&body.fields).unwrap_or_default();
        let applied: Vec<String> = types.get(ty).map(|d| d.schemas.clone()).unwrap_or_default();
        // Stored type settings may list a schema that has no project layer.
        if let Some(reject) = undefined_refusal(&rows, ty, &applied) {
            return Ok(Err(reject));
        }
        let schemas = data_schemas(&rows, Some(plan_id), &applied)?;
        let links = LinkGraph {
            ends: targets
                .iter()
                .map(|c| end_of(c, &rows, &snapshot.decided))
                .collect::<Result<_, _>>()?,
            // A new card has no incoming links, so no cycle can pass through it.
            reachable: vec![],
            incoming: vec![],
        };
        let plan = PlanSettings {
            lanes: snapshot.lanes.clone(),
            phases: snapshot.phases.clone(),
        };
        let decisions = decisions_of(snapshot);
        let groups = groups_of(snapshot);
        let input = CreateInput {
            // Sessions were refused above; the core checks again.
            writer: writer_of(snapshot, request),
            project_id,
            plan_id,
            workflows: &workflows,
            types: &types,
            plan: &plan,
            decisions: decisions.as_deref(),
            groups: groups.as_deref(),
            links: &links,
            refs: &refs::answers(self.registry, &[Operation::Create], snapshot),
            schemas: &schemas,
        };
        let create = CreateRequest {
            code: body.code.clone(),
            title: body.title.clone(),
            fields: body.fields,
        };
        let decided = match content::create(self.registry, &input, &create) {
            Ok(decided) => decided,
            Err(e) => {
                // The core knows the new card as 0. A refusal reads its code and plan only.
                let mut cards = snapshot.cards.clone();
                cards.push(CardHead {
                    id: 0,
                    code: create.code.clone(),
                    title: create.title.clone(),
                    title_v: 1,
                    fields: Value::Null,
                    project_id,
                    plan_id,
                    type_name: String::new(),
                    state: String::new(),
                    class: None,
                    decides: false,
                    archived: false,
                });
                let refs = Refs {
                    project: request.route.project.as_deref().unwrap_or_default(),
                    cards: &cards,
                    plans: base.auth.plans.as_deref(),
                };
                return Ok(Err(refusal(e, &refs, &BTreeMap::new())?));
            }
        };
        // Module index paths come from the core's rows; the store reads their values from
        // the fields like the schema paths.
        let mut indexed = indexed_paths(&schemas);
        indexed.extend(decided.index_rows.iter().map(|r| r.path.clone()));
        indexed.sort();
        indexed.dedup();
        let versions: Map<String, Value> = decided
            .versions
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect();
        let state = decided
            .card
            .fields
            .get("workflow")
            .and_then(|w| w.get("state"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let card = CardRef::New(0);
        let mut changes = vec![
            Change::InsertCard {
                id: None,
                code: body.code.clone(),
                title: body.title,
                fields: Value::Object(decided.card.fields),
                indexed,
            },
            Change::Event(EventRow {
                kind: "content".into(),
                project_id: Some(project_id),
                plan_id: Some(plan_id),
                card: Some(card),
                versions: Some(Value::Object(versions.clone())),
                to_state: state,
                payload: Some(json!({ "op": "create" })),
                ..EventRow::default()
            }),
        ];
        add_inbox(&mut changes, card, decided.inbox);
        Ok(Ok(Decision {
            changes,
            status: 201,
            response: json!({ "code": body.code, "versions": versions }),
            claim_hash: None,
        }))
    }
}

/// A core refusal of a content write as a rejection, card ids named as references;
/// `current` holds the card's versions for a version conflict.
pub(super) fn refusal(
    error: ContentError,
    refs: &Refs,
    current: &BTreeMap<String, u64>,
) -> Result<Reject, String> {
    let detail = match &error {
        ContentError::Invalid(e) => error_detail(e, current),
        ContentError::Rejected(r) if r.code == "field_invalid" => {
            field_invalid(r.detail.as_deref().unwrap_or_default()).detail
        }
        ContentError::Rejected(r) => {
            let mut d = json!({ "cards": refs.cards(&r.cards)? });
            if !r.path.is_empty() {
                d["path"] = refs.path(&r.path)?;
            }
            if let Some(text) = &r.detail {
                d["message"] = Value::from(text.as_str());
            }
            d
        }
        ContentError::Bug(message) => return Ok(bug(message.as_str())),
        ContentError::OutOfScope => Value::Null,
    };
    Ok(Reject {
        status: error.status(),
        code: error.code().into(),
        detail,
    })
}

impl WriteLogic for CreateLogic<'_> {
    fn plan_reads(&self, base: &Base, request: &WriteRequest) -> ReadPlan {
        // A session, or a write into an archived plan, is refused whatever it sends, and a
        // body that does not parse is refused before it needs any reads (decide parses it
        // again first). None of them reads anything.
        if base.auth.scope == Scope::Session || base.plan_archived {
            return ReadPlan::default();
        }
        let Ok(body) = parse(&request.body) else {
            return ReadPlan::default();
        };
        let mut reads = ReadPlan {
            plan_decisions: reads_decisions(self.registry, &[Operation::Create]),
            groups: reads_groups(self.registry, &[Operation::Create]),
            codes: target_codes(&body.fields)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, c)| c)
                .chain(refs::codes(self.registry, &body.fields))
                .collect(),
            card_plans: true,
            workflows: true,
            plan_settings: true,
            decisions: true,
            ..ReadPlan::default()
        };
        let ops = [Operation::Create];
        refs::plan(self.registry, &ops, &body.fields, None, &mut reads);
        reads
    }

    fn decide(&self, snapshot: &Snapshot, request: &WriteRequest) -> Result<Decision, Reject> {
        self.decide_inner(snapshot, request)
            .unwrap_or_else(|m| Err(bug(m)))
    }
}

#[cfg(test)]
mod tests {
    use super::valid_code;

    #[test]
    fn codes_start_with_a_letter_and_use_uppercase_and_digits() {
        for ok in ["A", "A1", "DEMO", "Z123456789ABCDEF"] {
            assert!(valid_code(ok), "{ok}");
        }
        for bad in ["", "1A", "a1", "A-1", "A 1", "AÉ", "Z123456789ABCDEFG"] {
            assert!(!valid_code(bad), "{bad}");
        }
    }
}
