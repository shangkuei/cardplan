//! A plan's content as YAML: settings, lanes, phases, links, schemas, milestones,
//! decisions, findings and cards, for a backup or a batch edit applied back later.

use super::card::{card_json, reach, readable, targets};
use super::plugins;
use super::token::Caller;
use crate::store::{CardHead, CardRow, PlanDecision, ReadStore, Rejection, Section, StoreError};
use cardplan_core::module::{Registry, builtin_schema};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Built-in schemas an export leaves out of a card's fields: the server writes them, and
/// state and history are not content.
const NOT_CONTENT: [&str; 2] = ["workflow", "audit"];

/// Built-in groups that hold nullable fields and nothing a card must have.
const NULLABLE_GROUPS: [&str; 1] = ["lifecycle"];

/// A YAML node whose mappings keep the order they are built in, so the file reads top
/// down; plain values keep the key order of their maps.
#[derive(Debug)]
enum Node {
    Map(Vec<(&'static str, Node)>),
    List(Vec<Node>),
    Value(Value),
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Node::Map(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Node::List(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Node::Value(value) => value.serialize(serializer),
        }
    }
}

fn val(value: impl Into<Value>) -> Node {
    Node::Value(value.into())
}

/// The plan `plan` of `project` as YAML, when `caller` may read it. Scope and missing
/// plans answer as the plan read does; cards in plans the caller cannot read show as
/// `{hidden: true}`, as in card reads.
pub async fn export<S: ReadStore>(
    store: &S,
    registry: &Registry,
    caller: &Caller,
    project: &str,
    plan: &str,
) -> Result<Result<String, Rejection>, StoreError> {
    let (set, plan_id) = match reach(store, caller, project, Some(plan)).await? {
        Ok(found) => found,
        Err(r) => return Ok(Err(r)),
    };
    let plan_id = plan_id.ok_or_else(|| StoreError::Internal("a plan without an id".into()))?;
    let detail = store
        .plan_detail(plan_id)
        .await?
        .ok_or_else(|| StoreError::Internal(format!("no plan {plan_id}")))?;
    let readable = readable(caller, project, &set);
    let show = |card: Option<&(String, i64)>| match card {
        Some((_, plan)) if readable.as_ref().is_some_and(|p| !p.contains(plan)) => {
            json!({"hidden": true})
        }
        Some((code, _)) => Value::from(code.clone()),
        // A card that is no longer in the project shows as null.
        None => Value::Null,
    };
    let row_card = |row: &CardRow| show(row.1.as_ref());

    let row = &detail.row;
    let settings = Node::Map(vec![
        ("project", val(row.project.clone())),
        ("slug", val(row.slug.clone())),
        ("title", val(row.title.clone())),
        ("workflows", val(json!(row.workflows))),
        ("kicker", val(detail.kicker.clone())),
        ("lede", val(detail.lede.clone())),
        ("revision", val(detail.revision.clone())),
        ("lane_label", val(detail.lane_label.clone())),
        ("preamble", val(detail.preamble.clone())),
        ("op_preamble", val(detail.op_preamble.clone())),
    ]);
    let links = detail
        .links
        .iter()
        .map(|(label, url)| {
            Node::Map(vec![
                ("label", val(label.clone())),
                ("url", val(url.clone())),
            ])
        })
        .collect();

    let mut schemas = Map::new();
    let mut project_schemas = Map::new();
    for def in &set.rows {
        match def.plan_id {
            None => {
                project_schemas.insert(
                    def.name.clone(),
                    json!({"version": def.version, "body": def.body}),
                );
            }
            Some(id) if id == plan_id => {
                schemas.insert(
                    def.name.clone(),
                    json!({"version": def.version, "body": def.body}),
                );
            }
            Some(_) => {}
        }
    }

    let milestones = store
        .plan_milestones(plan_id)
        .await?
        .into_iter()
        .map(|m| {
            Node::Map(vec![
                ("code", val(m.code)),
                ("title", val(m.title)),
                ("body", val(m.body)),
                ("lane", val(m.lane)),
                ("deps", val(m.deps.iter().map(row_card).collect::<Vec<_>>())),
            ])
        })
        .collect();

    let decisions = store.plan_decisions(plan_id).await?;
    let ord_of: HashMap<i64, i64> = decisions.iter().map(|d| (d.id, d.ord)).collect();
    let successor = |d: &PlanDecision| val(d.superseded_by.and_then(|id| ord_of.get(&id).copied()));
    let (mut free, mut recorded) = (vec![], vec![]);
    for d in &decisions {
        match d.card {
            None => free.push(Node::Map(vec![
                ("ord", val(d.ord)),
                ("title", val(d.title.clone())),
                ("body", val(d.body.clone())),
                ("ref", val(d.reference.clone())),
                ("decided_at", val(d.decided_at.clone())),
                ("superseded_by", successor(d)),
            ])),
            Some(_) => recorded.push(Node::Map(vec![
                ("ord", val(d.ord)),
                ("card", Node::Value(show(d.card_head.as_ref()))),
                ("title", val(d.title.clone())),
                ("body", val(d.body.clone())),
                ("decided_at", val(d.decided_at.clone())),
                ("reopened", val(d.reopened)),
                ("superseded_by", successor(d)),
            ])),
        }
    }

    let findings = store
        .plan_findings(plan_id)
        .await?
        .into_iter()
        .map(|f| {
            Node::Map(vec![
                ("ord", val(f.ord)),
                ("item", val(f.item)),
                ("result", val(f.result)),
                ("said", val(f.said)),
                (
                    "card",
                    Node::Value(f.card.as_ref().map_or(Value::Null, row_card)),
                ),
            ])
        })
        .collect();

    let heads = store.plan_cards(plan_id, None, None, &[]).await?;
    let others = targets(store, &heads, Some(registry)).await?;
    // Live numbers only: a released one stays in the store and is never handed out again.
    let mut reserved: HashMap<&str, Vec<Node>> = HashMap::new();
    let numbers = store.reservations(None, None).await?;
    for n in numbers
        .iter()
        .filter(|n| n.project == project && n.plan == plan && n.released_at.is_none())
    {
        reserved
            .entry(n.code.as_str())
            .or_default()
            .push(Node::Map(vec![
                ("namespace", val(n.namespace.clone())),
                ("value", val(n.value.clone())),
            ]));
    }
    let mut cards = Vec::new();
    for head in &heads {
        // As in card reads, one card's bad stored data leaves that card out, logged,
        // and a link or merge to no card of the project shows as null.
        let (fields, versions) = match content_of(registry, head, &others, readable.as_deref()) {
            Ok(content) => content,
            Err(m) => {
                eprintln!(
                    "cardplan-server: card {} left out of the export of plan {plan_id}: {m}",
                    head.id
                );
                continue;
            }
        };
        let mut card = vec![
            ("code", val(head.code.clone())),
            ("title", val(head.title.clone())),
            // What an apply checks the card's changed groups against.
            ("versions", Node::Value(versions)),
            ("fields", Node::Value(fields)),
        ];
        let numbers = reserved.remove(head.code.as_str()).unwrap_or_default();
        card.push(("reserved", Node::List(numbers)));
        cards.push(Node::Map(card));
    }

    let doc = Node::Map(vec![
        ("plan", settings),
        ("lanes", sections(&detail.lanes)),
        ("phases", sections(&detail.phases)),
        ("links", Node::List(links)),
        ("schemas", val(schemas)),
        ("project_schemas", val(project_schemas)),
        ("milestones", Node::List(milestones)),
        ("decisions", Node::List(free)),
        ("card_decisions", Node::List(recorded)),
        ("findings", Node::List(findings)),
        ("cards", Node::List(cards)),
    ]);
    serde_saphyr::to_string(&doc)
        .map(Ok)
        .map_err(|e| StoreError::Internal(format!("the export does not serialize: {e}")))
}

fn sections(list: &[Section]) -> Node {
    Node::List(
        list.iter()
            .map(|s| {
                Node::Map(vec![
                    ("key", val(s.key.clone())),
                    ("title", val(s.title.clone())),
                    ("note", val(s.note.clone())),
                ])
            })
            .collect(),
    )
}

/// A card's content fields as clients see them, without the workflow and audit, and its
/// versions.
fn content_of(
    registry: &Registry,
    head: &CardHead,
    others: &HashMap<i64, CardHead>,
    readable: Option<&[i64]>,
) -> Result<(Value, Value), String> {
    let (_, card) = card_json(head, others, readable, false, Some(registry))?;
    let versions = card.get("versions").cloned().unwrap_or(Value::Null);
    let mut fields = card
        .get("fields")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if let Value::Object(m) = &mut fields {
        for name in NOT_CONTENT {
            m.remove(name);
        }
        // A cleared built-in field reads as null, the way a file clears it.
        // A built-in group the card does not store at all is all nulls too.
        for name in NULLABLE_GROUPS {
            m.entry(name).or_insert_with(|| Value::Object(Map::new()));
        }
        for (name, value) in m.iter_mut() {
            let Value::Object(fields) = value else {
                continue;
            };
            plugins::to_file(registry, name, fields);
            let Some(schema) = builtin_schema(name) else {
                continue;
            };
            for field in schema.fields.iter().filter(|f| f.nullable) {
                fields.entry(field.name).or_insert(Value::Null);
            }
        }
    }
    Ok((fields, versions))
}
