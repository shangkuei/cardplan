//! `import artifact`: sends an artifact snapshot, then reads the plan's cards back and
//! checks each one against what the snapshot maps to.

use super::card::{encode, not_cardplan};
use super::{Get, Prepared};
use crate::cli::{Command, ImportCommand};
use crate::client::{Failure, Method};
use crate::output;
use crate::target::{self, PlanRef};
use crate::write::{Media, Write};
use cardplan_core::import::{CardImport, Import, PlanImport};
use cardplan_core::workflow::Workflow;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The actor imports write as (the server's import actor).
const ARTIFACT: &str = "artifact";

/// The largest snapshot the server takes.
const MAX_SNAPSHOT: u64 = 32 * 1024 * 1024;

/// Why a card was not read back.
const NOT_READ: &str = "not read back";

/// Why a status-only plan's other card was not compared.
const LEFT: &str = "not in the snapshot, left as it was";

/// An import resolved: its write and the snapshot it sends.
pub struct Resolved {
    /// Its body is the snapshot.
    pub prepared: Prepared,
    /// The plan a status-only import writes; `None` for a whole import.
    pub plan: Option<PlanRef>,
    pub project: String,
}

/// `import artifact`; `None` for any other command.
pub fn resolve(command: &Command, default: Option<&str>) -> Result<Option<Resolved>, Failure> {
    let Command::Import(ImportCommand::Artifact {
        file,
        project,
        status_only: _,
        plan,
        write,
    }) = command
    else {
        return Ok(None);
    };
    let plan = plan
        .as_deref()
        .map(|p| target::plan(p, default))
        .transpose()?;
    let project = match (&plan, project) {
        (Some(p), _) => p.project.clone(),
        (None, Some(p)) => target::project(Some(p), None)?,
        (None, None) => unreachable!("clap requires --project or --status-only"),
    };
    // A given id is checked before the file is read, so a bad one costs nothing.
    crate::write::write_id(write.write_id.as_deref())?;
    let cannot = |e: std::io::Error| format!("cannot read {}: {e}", file.display());
    // Refused here rather than after an upload the server cuts off.
    let meta = std::fs::metadata(file).map_err(cannot)?;
    // A rerun reads the file again, which a pipe cannot give.
    if !meta.is_file() {
        return Err(Failure::Local(format!(
            "{} is not a regular file; save the snapshot to a file first",
            file.display()
        )));
    }
    if meta.len() > MAX_SNAPSHOT {
        return Err(Failure::Local(format!(
            "{} is larger than the 32 MiB a server takes",
            file.display()
        )));
    }
    let snapshot = std::fs::read(file).map_err(cannot)?;
    // The rerun reads the same file again, so it names it whatever the directory.
    let file = std::path::absolute(file).unwrap_or_else(|_| file.clone());
    let mut rerun = vec![
        "import".to_owned(),
        "artifact".to_owned(),
        file.to_str()
            .ok_or_else(|| format!("{} is not a UTF-8 path; rename it", file.display()))?
            .to_owned(),
    ];
    let mut path = format!("/api/v1/import/artifact/{}", encode(&project));
    match &plan {
        Some(p) => {
            path.push_str(&format!("?statusOnly=1&plan={}", encode(&p.plan)));
            rerun.push("--status-only".into());
            rerun.push(format!("--plan={}", p.full()));
        }
        None => rerun.push(format!("--project={project}")),
    }
    let w = Write {
        method: Method::Post,
        path,
        body: snapshot,
        rerun,
        // The file is the user's: the rerun sends it again instead of a copy.
        content: false,
        media: Media::Json,
    };
    Ok(Some(Resolved {
        prepared: Prepared::new(w, write)?,
        plan,
        project,
    }))
}

/// One card's check: the differences found, by part.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub plan: String,
    pub code: String,
    /// What happened to the card as a whole: `None` when it was compared.
    pub absent: Option<&'static str>,
    /// Where its time comes from, when it is not checked.
    pub time: Option<&'static str>,
    pub differences: Vec<Difference>,
    /// Whether an absent card counts as not matching.
    pub counts: bool,
}

/// One value that does not match.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    /// `content`, `state`, `note`, `time` or `links`.
    pub part: &'static str,
    /// The field, such as `title` or `plan.lane`.
    pub field: String,
    pub expected: Value,
    pub found: Value,
}

/// The parts a card is checked on, in report order.
const PARTS: [&str; 5] = ["content", "state", "note", "time", "links"];

impl Check {
    fn part(&self, part: &str) -> &'static str {
        if self.absent.is_some() {
            "-"
        } else if self.differences.iter().any(|d| d.part == part) {
            "differs"
        } else if let Some(time) = self.time.filter(|_| part == "time") {
            time
        } else {
            "ok"
        }
    }

    fn ok(&self) -> bool {
        match self.absent {
            Some(_) => !self.counts,
            None => self.differences.is_empty(),
        }
    }
}

/// Maps the snapshot as the server did, for the check. `None` when this CLI's mapping
/// refuses what the server took (a server running another version of the mapping). A
/// server whose mapping maps the same snapshot differently shows as differences.
pub fn mapped(snapshot: &[u8]) -> Option<Import> {
    let value: Value = serde_json::from_slice(snapshot).ok()?;
    cardplan_core::import::map(&value, &[]).ok()
}

/// Reads the cards of each plan the import wrote and checks them against `import`. A
/// plan that cannot be read lists its snapshot cards as not read back, and the first
/// such failure comes back with the checks.
pub fn verify(
    import: &Import,
    project: &str,
    only: Option<&str>,
    get: &mut Get<'_>,
) -> (Vec<Check>, Option<Failure>) {
    let mut checks = Vec::new();
    let mut failure = None;
    for plan in &import.plans {
        if only.is_some_and(|p| p != plan.slug) {
            continue;
        }
        let read = match &failure {
            Some(_) => None,
            None => match read_plan(project, &plan.slug, get) {
                Ok(read) => Some(read),
                Err(f) => {
                    failure = Some(f);
                    None
                }
            },
        };
        match read {
            Some((initial, cards)) => checks.extend(check_plan(
                plan,
                &import.schema,
                &initial,
                only.is_some(),
                &cards,
            )),
            None => checks.extend(plan.cards.iter().map(|card| Check {
                plan: plan.slug.clone(),
                code: card.code.clone(),
                absent: Some(NOT_READ),
                time: None,
                differences: Vec::new(),
                counts: true,
            })),
        }
    }
    (checks, failure)
}

/// The initial state of a card type; `None` when its workflow is not one the server lists.
type Initial = Box<dyn Fn(&str) -> Option<String>>;

/// The initial states of a plan's cards by type, and its cards.
fn read_plan(
    project: &str,
    plan: &str,
    get: &mut Get<'_>,
) -> Result<(Initial, Vec<Value>), Failure> {
    let base = format!("/api/v1/plans/{}/{}", encode(project), encode(plan));
    // The stored plan's workflows, which a status-only import writes by.
    let stored = get(&base)?;
    let workflows = stored
        .pointer("/plan/workflows")
        .and_then(Value::as_object)
        .filter(|w| w.contains_key("default"))
        .ok_or_else(not_cardplan)?
        .clone();
    // The project's own workflows, read only when the plan uses one.
    let builtin = |name: &Value| Workflow::builtins().iter().any(|w| *name == w.name());
    let own = match workflows.values().all(builtin) {
        true => None,
        false => Some(super::workflow::listed(get, project)?),
    };
    let initial: Initial = Box::new(move |ty| {
        let name = workflows.get(ty).or_else(|| workflows.get("default"))?;
        super::workflow::initial(own.as_ref(), name.as_str()?)
    });
    let listed = get(&format!("{base}/cards"))?;
    let cards = listed["cards"].as_array().ok_or_else(not_cardplan)?;
    Ok((initial, cards.clone()))
}

/// Checks a plan's cards as read against the snapshot's: every snapshot card in its
/// order, then the plan's cards the snapshot does not have. `initial` gives a
/// type's initial state. A status-only import may leave a card that stays in its initial state
/// with no note as it was, time included, and leaves the plan's other cards alone, so
/// those are listed but do not count as differing.
pub fn check_plan(
    plan: &PlanImport,
    schema: &str,
    initial: &dyn Fn(&str) -> Option<String>,
    status_only: bool,
    cards: &[Value],
) -> Vec<Check> {
    let by_code: std::collections::HashMap<&str, &Value> = cards
        .iter()
        .filter_map(|c| Some((c["code"].as_str()?, c)))
        .collect();
    let find = |code: &str| by_code.get(code).copied();
    let mut checks: Vec<Check> = plan
        .cards
        .iter()
        .map(|card| match find(&card.code) {
            Some(found) => {
                let initial = initial(&card.type_name);
                let initial = initial.as_deref();
                // Whether the import wrote it shows in who last wrote its audit.
                let kept = status_only
                    && card.note.is_empty()
                    && (initial.is_none()
                        || card.state.as_deref().is_none_or(|s| Some(s) == initial))
                    && found.pointer("/fields/audit/updated_by") != Some(&json!(ARTIFACT));
                check_card(plan, card, schema, initial, kept, found)
            }
            None => Check {
                plan: plan.slug.clone(),
                code: card.code.clone(),
                absent: Some("missing"),
                time: None,
                differences: Vec::new(),
                counts: true,
            },
        })
        .collect();
    let known: BTreeSet<&str> = plan.cards.iter().map(|c| c.code.as_str()).collect();
    for card in cards {
        let code = card["code"].as_str().unwrap_or_default();
        if !known.contains(code) {
            checks.push(Check {
                plan: plan.slug.clone(),
                code: code.to_owned(),
                absent: Some(if status_only {
                    LEFT
                } else {
                    "not in the snapshot"
                }),
                time: None,
                differences: Vec::new(),
                counts: !status_only,
            });
        }
    }
    checks
}

fn check_card(
    plan: &PlanImport,
    card: &CardImport,
    schema: &str,
    initial: Option<&str>,
    kept: bool,
    found: &Value,
) -> Check {
    let fields = &found["fields"];
    let at = |pointer: &str| fields.pointer(pointer).cloned().unwrap_or(Value::Null);
    let text = |v: &Option<String>| v.clone().map_or(Value::Null, Value::from);
    let mut differences = Vec::new();
    let mut compare = |part: &'static str, field: &str, expected: Value, found: Value| {
        if expected != found {
            differences.push(Difference {
                part,
                field: field.to_owned(),
                expected,
                found,
            });
        }
    };

    compare(
        "content",
        "title",
        // The server stores the title trimmed.
        card.title.trim().into(),
        found["title"].clone(),
    );
    compare(
        "content",
        "type",
        card.type_name.clone().into(),
        at("/type/name"),
    );
    compare("content", "plan.lane", text(&card.lane), at("/plan/lane"));
    compare(
        "content",
        "plan.phase",
        text(&card.phase),
        at("/plan/phase"),
    );
    compare(
        "content",
        "plan.order",
        card.order.into(),
        at("/plan/order"),
    );
    compare(
        "content",
        "lifecycle.merged_into",
        text(&card.merged_into),
        at("/lifecycle/merged_into"),
    );
    let data = match fields.get(schema) {
        Some(Value::Object(found)) => found.clone(),
        _ => Map::new(),
    };
    for key in card.data.keys().chain(data.keys()).collect::<BTreeSet<_>>() {
        compare(
            "content",
            &format!("{schema}.{key}"),
            card.data.get(key).cloned().unwrap_or(Value::Null),
            data.get(key).cloned().unwrap_or(Value::Null),
        );
    }

    // A card with no source state stays in the initial state; a workflow the server
    // does not list leaves that state unknown, so it is not compared.
    if let Some(state) = card.state.as_deref().or(initial) {
        compare(
            "state",
            "workflow.state",
            state.into(),
            at("/workflow/state"),
        );
    }
    let claimed = fields.pointer("/workflow/claimed").unwrap_or(&Value::Null);
    if claimed != &Value::Bool(false) {
        compare("state", "workflow.claimed", false.into(), claimed.clone());
    }
    let note = match at("/workflow/note") {
        Value::Null => Value::from(""),
        note => note,
    };
    compare("note", "workflow.note", card.note.clone().into(), note);
    let time = match (&card.at, kept) {
        (_, true) => Some("kept"),
        (None, false) => Some("import"),
        (Some(_), false) => None,
    };
    if let (Some(time), None) = (&card.at, time) {
        compare(
            "time",
            "audit.updated_at",
            time.clone().into(),
            at("/audit/updated_at"),
        );
    }

    let starts: Vec<Value> = fields
        .pointer("/links/items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item["kind"] == "start")
        .map(|item| item["to"].clone())
        .collect();
    // Which cards, not their order: cards a status-only import finds may list them in
    // the order they were added.
    let mut expected: Vec<Value> = card.deps.iter().cloned().map(Value::from).collect();
    let mut starts = starts;
    expected.sort_by_key(Value::to_string);
    starts.sort_by_key(Value::to_string);
    compare(
        "links",
        "links.start",
        Value::Array(expected),
        Value::Array(starts),
    );

    Check {
        plan: plan.slug.clone(),
        code: card.code.clone(),
        absent: None,
        time,
        differences,
        counts: true,
    }
}

/// How many checks found a card that does not match.
pub fn failed(checks: &[Check]) -> usize {
    checks.iter().filter(|c| !c.ok()).count()
}

/// The report: the server's answer, the per-card table, each difference, and the review
/// list.
/// `checks` is `None` when the snapshot could not be mapped.
pub fn text(answer: &Value, checks: Option<&[Check]>) -> String {
    let mut out = String::new();
    let cards = output::cell(&answer["cards"]);
    match answer["plan"].as_str() {
        Some(plan) => out.push_str(&format!(
            "Imported the states of {cards} card(s) of {}/{} and {} decision(s)\n",
            output::cell(&answer["project"]),
            output::cell(&plan.into()),
            output::cell(&answer["decisions"])
        )),
        None => out.push_str(&format!(
            "Imported {cards} card(s) into {}\n",
            output::cell(&answer["project"])
        )),
    }
    match checks {
        None => out.push_str(
            "\nNot checked: this CLI cannot map the snapshot as the server did; compare the cards by hand\n",
        ),
        Some(checks) => {
            let headers = ["PLAN", "CARD", "CONTENT", "STATE", "NOTE", "TIME", "LINKS"];
            let rows: Vec<Vec<String>> = checks
                .iter()
                .map(|c| {
                    let mut row = vec![
                        output::cell(&c.plan.clone().into()),
                        output::cell(&c.code.clone().into()),
                    ];
                    row.extend(PARTS.iter().map(|p| c.part(p).to_owned()));
                    row
                })
                .collect();
            out.push('\n');
            out.push_str(&output::table(&headers, &rows));
            for c in checks {
                let card = output::cell(&format!("{}/{}", c.plan, c.code).into());
                if let Some(why) = c.absent {
                    out.push_str(&format!("{card}: {why}\n"));
                }
                for d in &c.differences {
                    out.push_str(&format!(
                        "{card}: {} is {}, the snapshot has {}\n",
                        output::cell(&d.field.clone().into()),
                        output::cell(&d.found.to_string().into()),
                        output::cell(&d.expected.to_string().into()),
                    ));
                }
            }
            // The plan's other cards a status-only import leaves alone are not compared.
            let read: Vec<&Check> = checks.iter().filter(|c| c.absent.is_none()).collect();
            let differ = read.iter().filter(|c| !c.differences.is_empty()).count();
            match (read.len(), differ) {
                (0, _) => out.push_str("No card was compared"),
                (n, 0) if read.len() == checks.iter().filter(|c| c.counts).count() => {
                    out.push_str(&format!("All {n} card(s) read match the snapshot"))
                }
                (n, 0) => out.push_str(&format!("{n} card(s) read match the snapshot")),
                (n, d) => out.push_str(&format!("{d} of {n} card(s) read do not match the snapshot")),
            }
            for (why, label) in [
                ("missing", "missing from the plan"),
                ("not in the snapshot", "in the plan but not in the snapshot"),
                (NOT_READ, "not read back"),
                (LEFT, "other card(s) left as they were"),
            ] {
                let n = checks.iter().filter(|c| c.absent == Some(why)).count();
                if n > 0 {
                    let card = if why == LEFT { "" } else { "card(s) " };
                    out.push_str(&format!("; {n} {card}{label}"));
                }
            }
            out.push('\n');
        }
    }
    let review = answer["review"].as_array().map_or(&[][..], Vec::as_slice);
    if review.is_empty() {
        out.push_str("\nNothing to review\n");
    } else {
        let at = |item: &Value, key: &str| output::cell(&item[key]);
        let rows: Vec<Vec<String>> = review
            .iter()
            .map(|r| {
                vec![
                    at(r, "plan"),
                    at(r, "card"),
                    at(r, "reason"),
                    at(r, "path"),
                    at(r, "detail"),
                ]
            })
            .collect();
        out.push_str(&format!("\nTo review ({}):\n", review.len()));
        out.push_str(&output::table(
            &["PLAN", "CARD", "REASON", "PATH", "DETAIL"],
            &rows,
        ));
    }
    out
}

/// The report as JSON: the server's answer and the checks.
/// `checks` is `None` when the snapshot could not be mapped.
pub fn json(answer: &Value, checks: Option<&[Check]>) -> Value {
    let checks = checks.map(|checks| {
        checks
            .iter()
            .map(|c| {
                let mut parts = Map::new();
                for p in PARTS {
                    parts.insert(p.into(), c.part(p).into());
                }
                json!({
                    "plan": c.plan,
                    "card": c.code,
                    "ok": c.ok(),
                    "compared": c.absent.is_none(),
                    "counts": c.counts,
                    "absent": c.absent,
                    "parts": parts,
                    "differences": c.differences.iter().map(|d| json!({
                        "part": d.part, "field": d.field,
                        "expected": d.expected, "found": d.found,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>()
    });
    let unchecked = match &checks {
        Some(_) => Value::Null,
        None => "unmapped".into(),
    };
    json!({ "import": answer, "checks": checks, "unchecked": unchecked })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import() -> Import {
        let snapshot = json!({
            "format": "cardplan-artifact-snapshot/1",
            "project": "demo", "schema": "demo", "shape": "database", "source": {},
            "plans": [{"slug": "main", "title": "Main", "collections": {
                "cards": [
                    {"id": "A1", "updatedAt": "2026-01-01T00:00:00Z",
                     "data": {"kind": "code", "title": "One"}},
                    {"id": "A2", "updatedAt": "2026-01-01T00:00:00Z",
                     "data": {"kind": "code", "title": "Two", "deps": ["A1"]}},
                ],
                "status": [{"id": "A2", "data": {"state": "review", "note": "Look.",
                                                  "updatedAt": "2026-01-02T00:00:00Z"}}],
                "meta": [],
            }}],
        });
        cardplan_core::import::map(&snapshot, &[]).unwrap()
    }

    /// A card as the server lists it, matching the snapshot's `A2`.
    fn a2() -> Value {
        json!({"code": "A2", "title": "Two", "fields": {
            "type": {"name": "code"},
            "plan": {"order": 2},
            "workflow": {"state": "review", "note": "Look.", "claimed": false},
            "audit": {"updated_at": "2026-01-02T00:00:00.000Z"},
            "links": {"items": [{"to": "A1", "kind": "start"}, {"to": "A1", "kind": "related"}]},
        }})
    }

    fn a1() -> Value {
        json!({"code": "A1", "title": "One", "fields": {
            "type": {"name": "code"},
            "plan": {"order": 1},
            "workflow": {"state": "todo", "claimed": false},
            "audit": {"updated_at": "2026-01-01T00:00:00.000Z"},
        }})
    }

    fn checks(status_only: bool, cards: &[Value]) -> Vec<Check> {
        let import = import();
        check_plan(
            &import.plans[0],
            &import.schema,
            &|_| Some("todo".into()),
            status_only,
            cards,
        )
    }

    #[test]
    fn matching_cards_pass_and_only_start_links_count() {
        let found = checks(false, &[a1(), a2()]);
        assert_eq!(failed(&found), 0, "{found:?}");
        // A card with no status starts in the workflow's initial state, with no note.
        assert_eq!(found[0].part("state"), "ok");
        assert_eq!(found[0].part("note"), "ok");
    }

    #[test]
    fn each_difference_names_its_part_field_and_both_values() {
        let mut card = a2();
        card["fields"]["workflow"]["note"] = json!("Other.");
        card["fields"]["workflow"]["claimed"] = json!(true);
        card["fields"]["links"]["items"] = json!([]);
        let found = checks(false, &[a1(), card]);
        let a2 = &found[1];
        let parts: Vec<(&str, &str)> = a2
            .differences
            .iter()
            .map(|d| (d.part, d.field.as_str()))
            .collect();
        assert_eq!(
            parts,
            [
                ("state", "workflow.claimed"),
                ("note", "workflow.note"),
                ("links", "links.start"),
            ]
        );
        assert_eq!(a2.differences[1].expected, json!("Look."));
        assert_eq!(a2.differences[1].found, json!("Other."));
        assert_eq!(
            [a2.part("content"), a2.part("state"), a2.part("time")],
            ["ok", "differs", "ok"]
        );
        assert_eq!(failed(&found), 1);
    }

    #[test]
    fn data_values_compare_both_ways() {
        let mut card = a1();
        card["fields"]["demo"] = json!({"extra": 1});
        let found = checks(false, &[card, a2()]);
        assert_eq!(found[0].differences.len(), 1, "{found:?}");
        assert_eq!(found[0].differences[0].field, "demo.extra");
        assert_eq!(found[0].differences[0].expected, Value::Null);
    }

    #[test]
    fn missing_and_extra_cards_fail_without_part_results() {
        let found = checks(false, &[a2(), json!({"code": "Z9", "fields": {}})]);
        assert_eq!(found[0].absent, Some("missing"));
        assert_eq!(found[2].code, "Z9");
        assert_eq!(found[2].absent, Some("not in the snapshot"));
        assert_eq!(found[2].part("state"), "-");
        assert_eq!(failed(&found), 2);
        let answer = json!({"project": "demo", "cards": 2, "review": []});
        let report = text(&answer, Some(&found));
        assert!(
            report.contains(
                "1 card(s) read match the snapshot; 1 card(s) missing from the plan; 1 card(s) in the plan but not in the snapshot\n"
            ),
            "{report}"
        );
        let unread: Vec<Check> = found
            .iter()
            .map(|c| Check {
                absent: Some(NOT_READ),
                ..c.clone()
            })
            .collect();
        assert!(
            text(&answer, Some(&unread))
                .contains("No card was compared; 3 card(s) not read back\n")
        );
    }

    #[test]
    fn a_status_only_import_keeps_the_time_of_a_card_it_leaves_alone() {
        let mut card = a1();
        card["fields"]["audit"]["updated_at"] = json!("2026-12-01T00:00:00.000Z");
        let found = checks(true, &[card.clone(), a2()]);
        assert_eq!(failed(&found), 0, "{found:?}");
        assert_eq!(found[0].part("time"), "kept");
        // A whole import writes every card's time.
        let found = checks(false, &[card, a2()]);
        assert_eq!(found[0].part("time"), "differs");
    }

    #[test]
    fn the_report_lists_cards_differences_and_review_items() {
        let mut card = a2();
        card["title"] = json!("Changed");
        let found = checks(false, &[a1(), card]);
        let answer = json!({"project": "demo", "cards": 2, "review": [
            {"plan": "main", "card": "A1", "reason": "status_missing",
             "path": "/plans/0/collections/cards/0/id", "detail": "no status document"},
        ]});
        let text = text(&answer, Some(&found));
        assert!(text.starts_with("Imported 2 card(s) into demo\n"), "{text}");
        assert!(
            text.contains("main/A2: title is \"Changed\", the snapshot has \"Two\"\n"),
            "{text}"
        );
        assert!(
            text.contains("1 of 2 card(s) read do not match the snapshot\n"),
            "{text}"
        );
        assert!(text.contains("To review (1):\n"), "{text}");
        let json = json(&answer, Some(&found));
        assert_eq!(json["checks"][1]["parts"]["content"], "differs");
        assert_eq!(json["checks"][1]["differences"][0]["field"], "title");

        let unchecked = super::text(&answer, None);
        assert!(unchecked.contains("Not checked"), "{unchecked}");
    }

    #[test]
    fn titles_compare_trimmed_and_start_links_in_any_order() {
        let mut card = a2();
        card["title"] = json!("Two");
        let import = {
            let mut import = import();
            import.plans[0].cards[1].title = " Two ".into();
            import.plans[0].cards[1].deps = vec!["A1".into(), "A3".into()];
            import
        };
        card["fields"]["links"]["items"] =
            json!([{"to": "A3", "kind": "start"}, {"to": "A1", "kind": "start"}]);
        let found = check_plan(
            &import.plans[0],
            &import.schema,
            &|_| Some("todo".into()),
            false,
            &[a1(), card],
        );
        assert_eq!(failed(&found), 0, "{found:?}");
    }

    #[test]
    fn a_status_only_import_lists_the_plans_other_cards_without_failing() {
        let extra = json!({"code": "B7", "fields": {}});
        let found = checks(true, &[a1(), a2(), extra.clone()]);
        assert_eq!(found[2].absent, Some("not in the snapshot, left as it was"));
        assert_eq!(failed(&found), 0, "{found:?}");
        let answer = json!({"project": "demo", "plan": "main", "cards": 1, "decisions": 0});
        let report = text(&answer, Some(&found));
        assert!(
            report.contains(
                "All 2 card(s) read match the snapshot; 1 other card(s) left as they were\n"
            ),
            "{report}"
        );
        // A whole import starts from an empty project, so an extra card is wrong there.
        assert_eq!(failed(&checks(false, &[a1(), a2(), extra])), 1);
    }

    #[test]
    fn a_time_the_status_only_import_wrote_is_checked() {
        let mut card = a1();
        card["fields"]["audit"] =
            json!({"updated_at": "2026-12-01T00:00:00.000Z", "updated_by": "artifact"});
        let found = checks(true, &[card, a2()]);
        assert_eq!(found[0].part("time"), "differs", "{found:?}");
    }

    #[test]
    fn the_rerun_names_the_file_by_its_absolute_path_and_the_mode() {
        let dir = std::env::temp_dir().join(format!("cardplan-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.json");
        std::fs::write(&file, b"{}").unwrap();
        let parse = |extra: &[&str]| {
            let mut args = vec!["cardplan", "import", "artifact", file.to_str().unwrap()];
            args.extend(extra);
            crate::cli::Cli::parse_args(args).unwrap()
        };
        let cli = parse(&["--status-only", "--plan=main", "--write-id=w1"]);
        let resolved = resolve(&cli.command, Some("demo")).unwrap().unwrap();
        let w = &resolved.prepared.write;
        assert_eq!(
            w.path,
            "/api/v1/import/artifact/demo?statusOnly=1&plan=main"
        );
        assert_eq!(w.body, b"{}");
        assert_eq!(resolved.prepared.write_id, "w1");
        assert_eq!(
            w.rerun,
            [
                "import",
                "artifact",
                file.to_str().unwrap(),
                "--status-only",
                "--plan=demo/main"
            ]
        );
        let cli = parse(&["--project=other"]);
        let resolved = resolve(&cli.command, Some("demo")).unwrap().unwrap();
        assert_eq!(
            resolved.prepared.write.path,
            "/api/v1/import/artifact/other"
        );
        assert_eq!(resolved.prepared.write.rerun[3], "--project=other");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unknown_workflow_leaves_a_card_without_source_state_unchecked() {
        let import = import();
        let mut card = a1();
        card["fields"]["workflow"]["state"] = json!("queued");
        let found = check_plan(
            &import.plans[0],
            &import.schema,
            &|_| None,
            true,
            &[card, a2()],
        );
        assert_eq!(failed(&found), 0, "{found:?}");
        // A2's source state may be that workflow's initial one, which the import leaves
        // alone, so a time no import wrote is kept.
        let mut import = import;
        import.plans[0].cards[1].note = String::new();
        let mut card = a2();
        card["fields"]["workflow"]["note"] = json!("");
        card["fields"]["audit"] = json!({"updated_at": "2026-12-01T00:00:00.000Z"});
        let found = check_plan(
            &import.plans[0],
            &import.schema,
            &|_| None,
            true,
            &[a1(), card],
        );
        assert_eq!(found[1].part("time"), "kept", "{found:?}");
    }

    #[test]
    fn the_json_says_why_nothing_was_checked() {
        let answer = json!({"project": "demo", "cards": 0, "review": []});
        assert_eq!(json(&answer, None)["unchecked"], "unmapped");
        assert_eq!(json(&answer, Some(&[]))["unchecked"], Value::Null);
    }

    #[test]
    fn a_cards_initial_state_follows_the_workflow_of_its_type() {
        let mut get = |path: &str| -> Result<Value, Failure> {
            Ok(match path {
                "/api/v1/plans/demo/main" => {
                    json!({"plan": {"workflows": {
                        "default": "own", "code": "merge-pr", "task": "gone"}}})
                }
                "/api/v1/workflows/demo" => {
                    json!({"workflows": [{"name": "own", "initial": "new"}]})
                }
                _ => json!({"cards": []}),
            })
        };
        let (initial, _) = read_plan("demo", "main", &mut get).unwrap();
        assert_eq!(initial("code").as_deref(), Some("todo"));
        assert_eq!(initial("op").as_deref(), Some("new"));
        assert_eq!(initial("task"), None);
    }

    #[test]
    fn a_plan_that_cannot_be_read_keeps_the_plans_read_before_it() {
        let mut import = import();
        let mut second = import.plans[0].clone();
        second.slug = "ops".into();
        import.plans.push(second);
        let mut get = |path: &str| -> Result<Value, Failure> {
            match path {
                "/api/v1/plans/demo/main" => {
                    Ok(json!({"plan": {"workflows": {"default": "deferrable"}}}))
                }
                "/api/v1/plans/demo/main/cards" => Ok(json!({"cards": [a1(), a2()]})),
                _ => Err(Failure::Local("timed out".into())),
            }
        };
        let (checks, failure) = verify(&import, "demo", None, &mut get);
        assert!(matches!(failure, Some(Failure::Local(m)) if m == "timed out"));
        assert_eq!(checks.len(), 4);
        assert!(checks[..2].iter().all(Check::ok), "{checks:?}");
        assert_eq!(checks[2].absent, Some("not read back"));
        assert_eq!(failed(&checks), 2);
        let answer = json!({"project": "demo", "cards": 4, "review": []});
        let report = text(&answer, Some(&checks));
        assert!(
            report.contains("2 card(s) read match the snapshot; 2 card(s) not read back\n"),
            "{report}"
        );
        assert!(
            text(&answer, Some(&[])).contains("No card was compared\n"),
            "nothing compared"
        );
    }

    #[test]
    fn a_snapshot_larger_than_a_server_takes_is_refused_before_sending() {
        let dir = std::env::temp_dir().join(format!("cardplan-import-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.json");
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(MAX_SNAPSHOT + 1).unwrap();
        let cli = crate::cli::Cli::parse_args([
            "cardplan",
            "import",
            "artifact",
            file.to_str().unwrap(),
            "--project=demo",
        ])
        .unwrap();
        let refused = resolve(&cli.command, None).err().unwrap();
        assert!(
            matches!(&refused, Failure::Local(m) if m.contains("32 MiB")),
            "{refused:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_that_is_not_a_regular_file_is_refused() {
        let cli = crate::cli::Cli::parse_args([
            "cardplan",
            "import",
            "artifact",
            "/dev/null",
            "--project=demo",
        ])
        .unwrap();
        let refused = resolve(&cli.command, None).err().unwrap();
        assert!(
            matches!(&refused, Failure::Local(m) if m.contains("not a regular file")),
            "{refused:?}"
        );
    }
}
