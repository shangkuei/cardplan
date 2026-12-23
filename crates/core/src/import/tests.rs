use serde_json::{Value, json};

use super::{FORMAT, Import, Issue, map};
use crate::module::TypeConfig;
use crate::schema::{Layer, SchemaDef};

/// The documents of a `.jsonl` file of the seed fixtures.
fn jsonl(dir: &str, file: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/import/{dir}/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    Value::Array(
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect(),
    )
}

fn json_file(dir: &str, file: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/import/{dir}/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn database() -> Value {
    json!({
        "format": FORMAT,
        "project": "demo",
        "schema": "demo",
        "shape": "database",
        "source": json_file("db-plan", "source.json"),
        "plans": [{
            "slug": "main",
            "title": "Seed plan",
            "revision": "r1",
            "collections": {
                "cards": jsonl("db-plan", "cards.jsonl"),
                "status": jsonl("db-plan", "status.jsonl"),
                "meta": jsonl("db-plan", "meta.jsonl"),
            },
        }],
    })
}

fn ok(snapshot: &Value) -> Import {
    map(snapshot, &[]).unwrap_or_else(|issues| panic!("{issues:#?}"))
}

fn issues(snapshot: &Value) -> Vec<Issue> {
    map(snapshot, &[]).expect_err("the snapshot should be refused")
}

fn has_issue(issues: &[Issue], path: &str, reason: &str) -> bool {
    issues.iter().any(|i| i.path == path && i.reason == reason)
}

fn reasons(import: &Import, card: Option<&str>) -> Vec<&'static str> {
    import
        .review
        .iter()
        .filter(|r| r.card.as_deref() == card)
        .map(|r| r.reason)
        .collect()
}

#[test]
fn a_database_snapshot_maps_every_card_with_its_status() {
    let import = ok(&database());
    assert_eq!(import.project, "demo");
    let plan = &import.plans[0];
    let follows = |ty| plan.workflows.of(Some(ty)).name().to_owned();
    assert_eq!(
        (follows("code"), follows("op")),
        ("deferrable-pr".into(), "deferrable".into())
    );
    assert_eq!(plan.revision.as_deref(), Some("r1"));
    assert_eq!(
        plan.preamble.as_deref(),
        Some("Seed opening text for {CODE} {TITLE} ({PAGE_URL}).")
    );
    let codes: Vec<&str> = plan.cards.iter().map(|c| c.code.as_str()).collect();
    assert_eq!(
        codes,
        ["S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8", "T1"]
    );
    let orders: Vec<i64> = plan.cards.iter().map(|c| c.order).collect();
    assert_eq!(orders, (1..=9).collect::<Vec<_>>());

    let s2 = &plan.cards[1];
    assert_eq!(s2.type_name, "code");
    assert_eq!(s2.lane.as_deref(), Some("fix"));
    assert_eq!(s2.phase.as_deref(), Some("read"));
    assert_eq!(s2.deps, ["S1"]);
    assert_eq!(s2.state.as_deref(), Some("review"));
    assert_eq!(s2.note, "種子備註 S2。");
    // The status's own time, cut to milliseconds.
    assert_eq!(s2.at.as_deref(), Some("2026-01-06T11:00:00.000Z"));
    assert_eq!(s2.data["title_en"], "seed card S2");
    assert_eq!(
        s2.data["asks"],
        json!(["種子問題 S2-1？", "種子問題 S2-2？"])
    );
    assert_eq!(s2.data["effort"], "low");
    assert_eq!(s2.data["model"], "Model A · effort high");

    let s7 = &plan.cards[6];
    assert_eq!(s7.type_name, "decision");
    assert_eq!(s7.data["decision_text"], "Seed decision S7.");
    assert_eq!(s7.data["detail_url"], "Seed plan S7.");
    assert_eq!(s7.data["detail_label"], "Seed planText S7.");
    assert_eq!(s7.data["order"], 107);
    assert!(!s7.data.contains_key("status") && !s7.data.contains_key("updatedAt"));

    assert_eq!(plan.cards[2].merged_into.as_deref(), Some("S2"));
    assert_eq!(plan.cards[7].merged_into.as_deref(), Some("T1"));
    assert_eq!(plan.cards[4].type_name, "operator");
    assert_eq!(plan.cards[4].state.as_deref(), Some("deferred"));

    // A card with no status document starts in the initial state, timed by its document.
    let t1 = &plan.cards[8];
    assert_eq!(t1.state, None);
    assert_eq!(t1.note, "");
    assert_eq!(t1.at.as_deref(), Some("2026-01-09T09:00:00.200Z"));
    assert_eq!(reasons(&import, Some("T1")), ["status_missing"]);
}

#[test]
fn a_database_snapshot_lists_what_to_review() {
    let import = ok(&database());
    let s7 = reasons(&import, Some("S7"));
    assert_eq!(
        s7,
        ["not_a_url", "dropped", "dropped"],
        "{:#?}",
        import.review
    );
    let plan_level = reasons(&import, None);
    assert!(plan_level.contains(&"dropped"), "meta/common's schema note");
    let near: Vec<&str> = import
        .review
        .iter()
        .filter(|r| r.reason == "near_duplicate")
        .map(|r| r.detail.as_str())
        .collect();
    assert_eq!(near.len(), 2, "{near:#?}");
    assert!(near.iter().any(|d| d.contains("\"op\" and \"operator\"")));
    assert!(near.iter().any(|d| d.contains("\"test\" and \"tests\"")));
    // Without lane or phase titles in the snapshot, each one used is titled by its key.
    let plan = &import.plans[0];
    let lanes: Vec<&str> = plan.lanes.iter().map(|l| l.key.as_str()).collect();
    assert_eq!(
        lanes,
        ["fix", "ui", "test", "tests", "design", "writes", "docs"]
    );
    assert!(plan.lanes.iter().all(|l| l.title == l.key));
    let untitled = plan_level.iter().filter(|r| **r == "lane_untitled").count();
    assert_eq!(untitled, 7);
    let phases: Vec<&str> = plan.phases.iter().map(|l| l.key.as_str()).collect();
    assert_eq!(phases, ["read", "after", "low", "write"]);
}

#[test]
fn lanes_and_decisions_the_export_took_from_the_page_are_kept() {
    let mut snapshot = database();
    snapshot["plans"][0]["lanes"] = json!([
        {"key": "ui", "title": "1. UI", "note": "Screens."},
        {"key": "fix", "title": "2. Fixes"},
    ]);
    snapshot["plans"][0]["phases"] = json!([{"key": "read", "title": "Now"}]);
    snapshot["plans"][0]["decisions"] = json!([{"title": "Rule B", "body": "One object."}]);
    let import = ok(&snapshot);
    let plan = &import.plans[0];
    assert_eq!(plan.lanes[0].title, "1. UI");
    assert_eq!(plan.lanes[0].note.as_deref(), Some("Screens."));
    assert_eq!(plan.lanes[1].title, "2. Fixes");
    assert_eq!(plan.lanes.len(), 7);
    assert_eq!(plan.phases[0].title, "Now");
    assert_eq!(plan.decisions.len(), 1);
    assert_eq!(plan.decisions[0].title, "Rule B");
    let count = |reason| import.review.iter().filter(|r| r.reason == reason).count();
    assert_eq!(count("lane_added"), 5, "{:#?}", import.review);
    assert_eq!(count("phase_added"), 3);
    let after = import
        .review
        .iter()
        .find(|r| r.detail.contains("phase \"after\""))
        .unwrap();
    // The first card that uses the phase.
    assert_eq!(after.path, "/plans/0/collections/cards/4/data/phase");
    assert!(!import.review.iter().any(|r| r.reason == "lane_untitled"));
}

#[test]
fn a_plan_without_code_cards_gets_their_workflow_too() {
    let mut snapshot = database();
    let mut second = snapshot["plans"][0].clone();
    second["slug"] = json!("second");
    second["collections"] = json!({"cards": [], "status": []});
    snapshot["plans"].as_array_mut().unwrap().push(second);
    let import = ok(&snapshot);
    for plan in &import.plans {
        assert_eq!(plan.workflows.of(Some("code")).name(), "deferrable-pr");
    }
}

#[test]
fn the_database_settings_parse_as_type_settings_and_a_data_schema() {
    let import = ok(&database());
    let types = TypeConfig::parse(&import.types, &[]).expect("type settings");
    for kind in ["code", "op", "operator", "review", "decision", "docs"] {
        let def = types.get(kind).unwrap_or_else(|| panic!("{kind}"));
        assert_eq!(def.schemas, ["demo"]);
    }
    let handled_by = |kind| types.get(kind).unwrap().handled_by.as_str();
    assert_eq!((handled_by("code"), handled_by("op")), ("session", "owner"));
    SchemaDef::parse(&import.definition, Layer::Project, &[]).expect("data schema");
}

#[test]
fn unknown_keys_kinds_and_wrong_types_refuse_the_snapshot() {
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[0]["data"]["colour"] = json!("red");
    cards[1]["data"]["kind"] = json!("chore");
    cards[2]["data"]["deps"] = json!("S1");
    cards[3]["data"]["order"] = json!("1");
    cards[4]["extra"] = json!(1);
    let found = issues(&snapshot);
    let base = "/plans/0/collections/cards";
    assert!(
        has_issue(&found, &format!("{base}/0/data/colour"), "unknown"),
        "{found:#?}"
    );
    assert!(has_issue(&found, &format!("{base}/1/data/kind"), "unknown"));
    assert!(has_issue(&found, &format!("{base}/2/data/deps"), "invalid"));
    assert!(has_issue(
        &found,
        &format!("{base}/3/data/order"),
        "invalid"
    ));
    assert!(has_issue(&found, &format!("{base}/4/extra"), "unknown"));
}

#[test]
fn the_snapshot_header_is_checked() {
    let mut snapshot = database();
    snapshot["format"] = json!("other/1");
    snapshot["schema"] = json!("plan");
    snapshot["shape"] = json!("sheet");
    snapshot["owner"] = json!("me");
    let found = issues(&snapshot);
    assert!(has_issue(&found, "/format", "unknown"), "{found:#?}");
    assert!(has_issue(&found, "/schema", "invalid"));
    assert!(has_issue(&found, "/shape", "unknown"));
    assert!(has_issue(&found, "/owner", "unknown"));

    let mut snapshot = database();
    snapshot["plans"] = json!([]);
    assert!(has_issue(&issues(&snapshot), "/plans", "invalid"));
    assert!(has_issue(&issues(&json!([])), "", "invalid"));
}

#[test]
fn a_code_in_two_plans_refuses_the_snapshot() {
    let mut snapshot = database();
    let mut second = snapshot["plans"][0].clone();
    second["slug"] = json!("old");
    snapshot["plans"].as_array_mut().unwrap().push(second);
    let found = issues(&snapshot);
    let dups: Vec<&Issue> = found.iter().filter(|i| i.reason == "duplicate").collect();
    assert_eq!(dups.len(), 9, "{found:#?}");
    assert_eq!(dups[0].path, "/plans/1/collections/cards/0/id");
    assert_eq!(dups[8].path, "/plans/1/collections/cards/8/id");
    assert!(
        dups[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("plans main and old")
    );

    let mut snapshot = database();
    let second = snapshot["plans"][0].clone();
    snapshot["plans"].as_array_mut().unwrap().push(second);
    assert!(has_issue(&issues(&snapshot), "/plans/1/slug", "duplicate"));
}

#[test]
fn references_must_name_cards_of_the_snapshot() {
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[1]["data"]["deps"] = json!(["S1", "X9"]);
    cards[2]["data"]["mergedInto"] = json!("S3");
    cards[3]["data"]["mergedInto"] = json!("Q1");
    snapshot["plans"][0]["collections"]["status"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "Z1", "data": {"state": "todo"}}));
    let found = issues(&snapshot);
    let base = "/plans/0/collections/cards";
    assert!(
        has_issue(&found, &format!("{base}/1/data/deps"), "unknown_card"),
        "{found:#?}"
    );
    assert!(has_issue(
        &found,
        &format!("{base}/2/data/mergedInto"),
        "invalid"
    ));
    assert!(has_issue(
        &found,
        &format!("{base}/3/data/mergedInto"),
        "unknown_card"
    ));
    assert!(has_issue(
        &found,
        "/plans/0/collections/status/8/id",
        "unknown_card"
    ));
}

#[test]
fn source_times_fall_back_and_unreadable_ones_are_listed() {
    let mut snapshot = database();
    let status = &mut snapshot["plans"][0]["collections"]["status"];
    // An unreadable own time: the document's time is used, for review.
    status[0]["data"]["updatedAt"] = json!("5 Jan 2026");
    // A missing own time: the document's time is used, for review.
    status[1]["data"]
        .as_object_mut()
        .unwrap()
        .remove("updatedAt");
    let import = ok(&snapshot);
    let plan = &import.plans[0];
    assert_eq!(
        plan.cards[0].at.as_deref(),
        Some("2026-01-05T12:00:01.000Z")
    );
    assert_eq!(
        plan.cards[1].at.as_deref(),
        Some("2026-01-06T11:00:01.123Z")
    );
    assert_eq!(reasons(&import, Some("S1")), ["time_fallback"]);
    assert_eq!(reasons(&import, Some("S2")), ["time_fallback"]);

    // Both status times unreadable: the card document's time is used, for review.
    let mut snapshot = database();
    let status = &mut snapshot["plans"][0]["collections"]["status"][0];
    status["data"]["updatedAt"] = json!("soon");
    status["updatedAt"] = json!("later");
    let import = ok(&snapshot);
    assert_eq!(
        import.plans[0].cards[0].at.as_deref(),
        Some("2026-01-05T09:10:00.123Z")
    );
    let review = import
        .review
        .iter()
        .find(|r| r.card.as_deref() == Some("S1"));
    let review = review.expect("a review item for S1");
    assert_eq!(review.reason, "time_fallback");
    assert_eq!(review.path, "/plans/0/collections/cards/0/updatedAt");

    // No readable time anywhere: no time, listed for review.
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][0]["updatedAt"] = json!("never");
    let status = &mut snapshot["plans"][0]["collections"]["status"][0];
    status["data"]["updatedAt"] = json!("soon");
    status["updatedAt"] = json!("later");
    let import = ok(&snapshot);
    assert_eq!(import.plans[0].cards[0].at, None);
    assert_eq!(reasons(&import, Some("S1")), ["time_missing"]);
}

#[test]
fn notes_longer_than_a_workflow_note_refuse() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["status"][0]["data"]["note"] = json!("字".repeat(201));
    let found = issues(&snapshot);
    assert!(
        has_issue(
            &found,
            "/plans/0/collections/status/0/data/note",
            "too_long"
        ),
        "{found:#?}"
    );
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["status"][0]["data"]["note"] = json!("字".repeat(200));
    ok(&snapshot);
}

#[test]
fn bad_codes_and_repeated_documents_refuse() {
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[0]["id"] = json!("s1");
    let dup = cards[1].clone();
    cards.as_array_mut().unwrap().push(dup);
    let found = issues(&snapshot);
    assert!(
        has_issue(&found, "/plans/0/collections/cards/0/id", "invalid"),
        "{found:#?}"
    );
    assert!(has_issue(
        &found,
        "/plans/0/collections/cards/9/id",
        "duplicate"
    ));
}

#[test]
fn a_dependency_listed_twice_is_imported_once() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][5]["data"]["deps"] = json!(["S2", "S5", "S2"]);
    let import = ok(&snapshot);
    assert_eq!(import.plans[0].cards[5].deps, ["S2", "S5"]);
    assert_eq!(reasons(&import, Some("S6")), ["dropped"]);
}

#[test]
fn states_outside_the_workflow_refuse() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["status"][0]["data"]["state"] = json!("merged");
    let found = issues(&snapshot);
    assert!(
        has_issue(
            &found,
            "/plans/0/collections/status/0/data/state",
            "unknown"
        ),
        "{found:#?}"
    );
}

#[test]
fn self_links_link_cycles_and_merge_loops_refuse() {
    let base = "/plans/0/collections/cards";
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][1]["data"]["deps"] = json!(["S2"]);
    assert!(has_issue(
        &issues(&snapshot),
        &format!("{base}/1/data/deps"),
        "invalid"
    ));

    let mut snapshot = database();
    // S1 waits on S6, which waits on S2, which waits on S1.
    snapshot["plans"][0]["collections"]["cards"][0]["data"]["deps"] = json!(["S6"]);
    let found = issues(&snapshot);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(found[0].detail.as_deref().unwrap().contains("form a cycle"));

    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[2]["data"]["mergedInto"] = json!("S4");
    cards[3]["data"]["mergedInto"] = json!("S3");
    let found = issues(&snapshot);
    assert!(
        has_issue(&found, &format!("{base}/2/data/mergedInto"), "invalid"),
        "{found:#?}"
    );
    assert!(has_issue(
        &found,
        &format!("{base}/3/data/mergedInto"),
        "invalid"
    ));

    // A chain of merges is fine.
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][3]["data"]["mergedInto"] = json!("S3");
    ok(&snapshot);
}

#[test]
fn blank_lanes_and_phases_refuse() {
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[1]["data"]["category"] = json!(" ");
    cards[1]["data"]["phase"] = json!("");
    let found = issues(&snapshot);
    assert!(has_issue(
        &found,
        "/plans/0/collections/cards/1/data/category",
        "invalid"
    ));
    assert!(has_issue(
        &found,
        "/plans/0/collections/cards/1/data/phase",
        "invalid"
    ));
}

#[test]
fn data_fields_named_like_a_plugin_refuse() {
    let found = map(&database(), &["priority"]).expect_err("refused");
    assert!(has_issue(&found, "/schema", "invalid"), "{found:#?}");
}

#[test]
fn a_card_with_no_time_at_all_is_listed() {
    let mut snapshot = database();
    let card = snapshot["plans"][0]["collections"]["cards"][8]
        .as_object_mut()
        .unwrap();
    card.remove("updatedAt");
    let import = ok(&snapshot);
    assert_eq!(import.plans[0].cards[8].at, None);
    let review = import
        .review
        .iter()
        .find(|r| r.reason == "time_missing")
        .expect("time_missing");
    assert_eq!(review.path, "/plans/0/collections/cards/8/updatedAt");
    assert_eq!(
        review.detail,
        "no time given; the import's own time is used"
    );
}

#[test]
fn a_card_that_does_not_map_still_counts_as_held() {
    // S1 has no title, so it does not map; S2's link to it is not reported again,
    // and a cycle elsewhere is still found.
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[0]["data"].as_object_mut().unwrap().remove("title");
    cards[4]["data"]["deps"] = json!(["S6"]);
    let found = issues(&snapshot);
    assert!(
        !found.iter().any(|i| i.reason == "unknown_card"),
        "{found:#?}"
    );
    assert!(has_issue(
        &found,
        "/plans/0/collections/cards/0/data/title",
        "required"
    ));
    assert!(
        found.iter().any(|i| i
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("form a cycle"))),
        "{found:#?}"
    );
}

#[test]
fn cards_take_the_order_the_page_shows_them_in() {
    let mut snapshot = database();
    let cards = snapshot["plans"][0]["collections"]["cards"]
        .as_array_mut()
        .unwrap();
    // Listed S10 before S9 (as text sorts them); the page shows S9 first.
    let mut s9 = cards[0].clone();
    s9["id"] = json!("S9");
    let mut s10 = cards[0].clone();
    s10["id"] = json!("S10");
    cards.insert(0, s9);
    cards.insert(0, s10);
    let import = ok(&snapshot);
    let order: Vec<(&str, i64, usize)> = import.plans[0]
        .cards
        .iter()
        .map(|c| (c.code.as_str(), c.order, c.index))
        .collect();
    assert_eq!(
        order[..10],
        [
            ("S1", 1, 2),
            ("S2", 2, 3),
            ("S3", 3, 4),
            ("S4", 4, 5),
            ("S5", 5, 6),
            ("S6", 6, 7),
            ("S7", 7, 8),
            ("S8", 8, 9),
            ("S9", 9, 1),
            ("S10", 10, 0),
        ]
    );
}

#[test]
fn null_plan_lists_and_dropped_keys_are_no_value() {
    let mut snapshot = database();
    let plan = &mut snapshot["plans"][0];
    plan["decisions"] = Value::Null;
    plan["lanes"] = Value::Null;
    plan["collections"]["meta"] = Value::Null;
    plan["collections"]["cards"][6]["data"]["status"] = Value::Null;
    plan["collections"]["cards"][6]["data"]["updatedAt"] = Value::Null;
    let import = ok(&snapshot);
    assert!(
        !import
            .review
            .iter()
            .any(|r| r.card.as_deref() == Some("S7") && r.reason == "dropped"),
        "{:#?}",
        import.review
    );
}

#[test]
fn null_is_no_value() {
    let mut snapshot = database();
    let cards = &mut snapshot["plans"][0]["collections"]["cards"];
    cards[1]["data"]["mergedInto"] = Value::Null;
    cards[1]["data"]["category"] = Value::Null;
    let import = ok(&snapshot);
    assert_eq!(import.plans[0].cards[1].merged_into, None);
    assert_eq!(import.plans[0].cards[1].lane, None);

    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][1]["data"]["title"] = Value::Null;
    let found = issues(&snapshot);
    assert!(
        has_issue(
            &found,
            "/plans/0/collections/cards/1/data/title",
            "required"
        ),
        "{found:#?}"
    );
}

#[test]
fn a_cycle_is_found_alongside_other_issues() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][0]["data"]["deps"] = json!(["S6"]);
    snapshot["plans"][0]["collections"]["status"][1]["data"]["note"] = json!("字".repeat(201));
    let found = issues(&snapshot);
    assert!(found.iter().any(|i| i.reason == "too_long"), "{found:#?}");
    assert!(found.iter().any(|i| {
        i.detail
            .as_deref()
            .is_some_and(|d| d.contains("form a cycle"))
    }));
}

#[test]
fn mixed_code_forms_sort_without_panicking() {
    let mut snapshot = database();
    let cards = snapshot["plans"][0]["collections"]["cards"]
        .as_array_mut()
        .unwrap();
    let template = cards[0].clone();
    for n in 0..60 {
        for code in [format!("Q{n}"), format!("Q{n}X")] {
            let mut card = template.clone();
            card["id"] = json!(code);
            cards.push(card);
        }
    }
    let import = ok(&snapshot);
    let codes: Vec<&str> = import.plans[0]
        .cards
        .iter()
        .map(|c| c.code.as_str())
        .filter(|c| ["Q2", "Q10", "Q1X"].contains(c))
        .collect();
    assert_eq!(codes, ["Q2", "Q10", "Q1X"]);
}

#[test]
fn lane_review_paths_point_at_the_card_document() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"]
        .as_array_mut()
        .unwrap()
        .rotate_left(1);
    let import = ok(&snapshot);
    let after = import
        .review
        .iter()
        .find(|r| r.reason == "phase_untitled" && r.detail.contains("\"after\""))
        .expect("phase after");
    // S5 was cards/4; after the rotation it is cards/3.
    assert_eq!(after.path, "/plans/0/collections/cards/3/data/phase");
}

#[test]
fn a_time_that_is_not_text_is_listed_not_refused() {
    let mut snapshot = database();
    let status = &mut snapshot["plans"][0]["collections"]["status"][0];
    status["data"]["updatedAt"] = json!(1_767_600_000_000_i64);
    let import = ok(&snapshot);
    assert_eq!(reasons(&import, Some("S1")), ["time_fallback"]);
}

#[test]
fn a_status_of_a_card_that_does_not_map_is_not_reported_again() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][0]["data"] = json!(5);
    let found = issues(&snapshot);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(has_issue(
        &found,
        "/plans/0/collections/cards/0/data",
        "invalid"
    ));
}

#[test]
fn source_must_be_an_object_and_null_required_keys_are_missing() {
    let mut snapshot = database();
    snapshot["source"] = json!("x");
    assert!(has_issue(&issues(&snapshot), "/source", "invalid"));

    let mut snapshot = database();
    snapshot["plans"][0]["collections"] = Value::Null;
    assert!(has_issue(
        &issues(&snapshot),
        "/plans/0/collections",
        "required"
    ));
}

#[test]
fn issue_paths_count_plans_that_do_not_map() {
    let mut snapshot = database();
    let mut broken = snapshot["plans"][0].clone();
    broken.as_object_mut().unwrap().remove("slug");
    broken["collections"]["cards"] = json!([
        {"id": "B1", "data": {"title": "t", "kind": "code"}}
    ]);
    broken["collections"]["status"] = json!([]);
    let plans = snapshot["plans"].as_array_mut().unwrap();
    plans.insert(0, broken);
    plans[1]["collections"]["cards"][1]["data"]["deps"] = json!(["S1", "B1", "X9"]);
    let found = issues(&snapshot);
    assert!(has_issue(&found, "/plans/0/slug", "required"), "{found:#?}");
    let unknown: Vec<_> = found
        .iter()
        .filter(|i| i.reason == "unknown_card")
        .collect();
    assert_eq!(unknown.len(), 1, "{found:#?}");
    assert_eq!(unknown[0].path, "/plans/1/collections/cards/1/data/deps");
    assert!(unknown[0].detail.as_deref().unwrap().contains("X9"));
}

#[test]
fn a_card_merged_into_itself_is_reported_once() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"][2]["data"]["mergedInto"] = json!("S3");
    let found = issues(&snapshot);
    assert_eq!(found.len(), 1, "{found:#?}");
}

#[test]
fn a_status_in_another_plan_than_its_card_refuses() {
    let mut snapshot = database();
    let mut second = snapshot["plans"][0].clone();
    second["slug"] = json!("second");
    second["collections"]["cards"] = json!([]);
    second["collections"]["meta"] = json!([]);
    let status = snapshot["plans"][0]["collections"]["status"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    second["collections"]["status"] = json!([status]);
    snapshot["plans"].as_array_mut().unwrap().push(second);
    let found = issues(&snapshot);
    assert!(
        has_issue(&found, "/plans/1/collections/status/0/id", "unknown_card"),
        "{found:#?}"
    );
}

#[test]
fn statuses_beside_a_broken_card_list_are_not_reported_again() {
    let mut snapshot = database();
    snapshot["plans"][0]["collections"]["cards"] = json!({});
    let found = issues(&snapshot);
    assert!(
        !found.iter().any(|i| i.reason == "unknown_card"),
        "{found:#?}"
    );

    let mut snapshot = database();
    snapshot["format"] = json!(1);
    assert!(has_issue(&issues(&snapshot), "/format", "invalid"));
}
