use std::path::PathBuf;

use cardplan_core::card::Card;
use cardplan_core::prompt::{
    CODE_PROGRESS, INBOX_FLAGS, ON_FAILURE, OP_PROGRESS, Placeholders, PreambleKind, Preambles,
    compose,
};
use cardplan_core::schema::{DataSchema, Layer, SchemaDef, merge};
use serde_json::{Value, json};

fn schema(name: &str, properties: Value) -> DataSchema {
    let def = SchemaDef::parse(&json!({ "properties": properties }), Layer::Project, &[]).unwrap();
    merge(name, Some(&def), None).unwrap()
}

/// A schema whose fields carry roles under names the engine does not know.
fn with_title_en() -> DataSchema {
    schema(
        "extra",
        json!({
            "english": {"type": "string", "x-role": "title_en"},
            "instruction": {"type": "string", "x-role": "prompt"},
            "body": {"type": "string"}
        }),
    )
}

fn without_title_en() -> DataSchema {
    schema(
        "plain",
        json!({"instruction": {"type": "string", "x-role": "prompt"}}),
    )
}

fn places() -> Placeholders<'static> {
    Placeholders {
        project: "proj",
        plan: "round1",
        page_url: "https://cards.example/proj/K1",
        done_state: "merged",
    }
}

#[test]
fn preamble_kind_parses_the_two_names() {
    assert_eq!(
        PreambleKind::parse("preamble"),
        Some(PreambleKind::Preamble)
    );
    assert_eq!(
        PreambleKind::parse("op_preamble"),
        Some(PreambleKind::OpPreamble)
    );
    assert_eq!(PreambleKind::parse("other"), None);
    assert_eq!(PreambleKind::OpPreamble.as_str(), "op_preamble");
}

#[test]
fn the_type_picks_which_preamble_and_none_adds_nothing() {
    let both = Preambles {
        preamble: Some("CODE TEXT"),
        op_preamble: Some("OP TEXT"),
    };
    assert_eq!(both.select(Some(PreambleKind::Preamble)), Some("CODE TEXT"));
    assert_eq!(both.select(Some(PreambleKind::OpPreamble)), Some("OP TEXT"));
    assert_eq!(both.select(None), None);

    let unset = Preambles {
        preamble: Some(""),
        op_preamble: None,
    };
    assert_eq!(unset.select(Some(PreambleKind::Preamble)), None);
    assert_eq!(unset.select(Some(PreambleKind::OpPreamble)), None);
}

#[test]
fn preamble_item_line_and_prompt_are_joined_by_blank_lines() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema(
        "extra",
        &json!({"english": "Card one", "instruction": "Do it."}),
    )
    .unwrap();
    assert_eq!(
        compose(&card, &[&s], Some("Shared text."), &places()),
        "Shared text.\n\nItem K1: Card one\n\nDo it."
    );
    assert_eq!(
        compose(&card, &[&s], None, &places()),
        "Item K1: Card one\n\nDo it."
    );
}

#[test]
fn the_item_line_needs_a_title_en_role_not_a_field_name() {
    let s = without_title_en();
    let named = schema(
        "named",
        json!({"title_en": {"type": "string"}, "prompt": {"type": "string"}}),
    );
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("plain", &json!({"instruction": "Do it."}))
        .unwrap();
    card.write_data_schema(
        "named",
        &json!({"title_en": "Card one", "prompt": "Not this."}),
    )
    .unwrap();
    assert_eq!(
        compose(&card, &[&s, &named], Some("Shared."), &places()),
        "Shared.\n\nDo it."
    );
}

#[test]
fn an_empty_title_en_falls_back_to_the_card_title() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("extra", &json!({"english": "", "instruction": "Do it."}))
        .unwrap();
    assert_eq!(
        compose(&card, &[&s], None, &places()),
        "Item K1: 卡片一\n\nDo it."
    );
}

#[test]
fn trailing_whitespace_and_blank_parts_are_dropped() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema(
        "extra",
        &json!({"english": "Card one", "instruction": "Do it.\n"}),
    )
    .unwrap();
    assert_eq!(
        compose(&card, &[&s], Some("Shared text.\n"), &places()),
        "Shared text.\n\nItem K1: Card one\n\nDo it."
    );
    assert_eq!(
        compose(&card, &[&s], Some(" \n"), &places()),
        "Item K1: Card one\n\nDo it."
    );
}

#[test]
fn a_card_without_a_prompt_gets_no_trailing_blank_line() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("extra", &json!({"english": "Card one"}))
        .unwrap();
    assert_eq!(
        compose(&card, &[&s], Some("Shared."), &places()),
        "Shared.\n\nItem K1: Card one"
    );
}

#[test]
fn every_placeholder_is_substituted_everywhere() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema(
        "extra",
        &json!({"english": "Card one", "instruction": "{CODE} {TITLE} {REF} again {CODE}"}),
    )
    .unwrap();
    let preamble = "{CODE}|{TITLE}|{PAGE_URL}|{PLAN}|{REF}|{DONE_STATE}|{UNKNOWN}|{{CODE}}|{CODE";
    assert_eq!(
        compose(&card, &[&s], Some(preamble), &places()),
        "K1|Card one|https://cards.example/proj/K1|proj/round1|proj/K1|merged|{UNKNOWN}|{K1}|{CODE\n\n\
         Item K1: Card one\n\n\
         K1 Card one proj/K1 again K1"
    );
}

#[test]
fn title_is_the_card_title_when_there_is_no_title_en_role() {
    let s = without_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("plain", &json!({"instruction": "{TITLE}"}))
        .unwrap();
    assert_eq!(
        compose(&card, &[&s], Some("{CODE} {TITLE}"), &places()),
        "K1 卡片一\n\n卡片一"
    );
}

#[test]
fn substituted_values_are_not_substituted_again() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "{REF}");
    card.write_data_schema(
        "extra",
        &json!({"english": "{CODE} {PAGE_URL}", "instruction": "{TITLE}"}),
    )
    .unwrap();
    assert_eq!(
        compose(&card, &[&s], None, &places()),
        "Item K1: {CODE} {PAGE_URL}\n\n{CODE} {PAGE_URL}"
    );
}

#[test]
fn both_progress_sections_share_the_failure_text() {
    assert!(ON_FAILURE.starts_with("When a command fails:\n"));
    assert!(CODE_PROGRESS.ends_with(ON_FAILURE));
    assert!(OP_PROGRESS.ends_with(ON_FAILURE));
    assert_ne!(CODE_PROGRESS, OP_PROGRESS);
    assert!(CODE_PROGRESS.contains("--pr N"));
    assert!(!OP_PROGRESS.contains("--pr"));
}

/// Every `{NAME}` left in `text`, NAME being uppercase letters and underscores.
fn leftover_placeholders(text: &str) -> Vec<String> {
    text.split('{')
        .skip(1)
        .filter_map(|s| s.split_once('}').map(|(name, _)| name))
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn leftover_placeholders_finds_unknown_names() {
    assert_eq!(leftover_placeholders("a {PR_URL} {x} {} b"), vec!["PR_URL"]);
}

#[test]
fn progress_sections_use_only_known_placeholders() {
    let s = without_title_en();
    let card = Card::new(1, "K1", "卡片一");
    for text in [CODE_PROGRESS, OP_PROGRESS] {
        let out = compose(&card, &[&s], Some(text), &places());
        assert!(out.contains("cardplan prime proj/K1 --json"), "{out}");
        assert!(out.contains("cardplan status proj/K1 merged"), "{out}");
        assert_eq!(leftover_placeholders(&out), Vec::<String>::new(), "{out}");
    }
}

// Golden tests: cards from the seed plans in fixtures/import. The layout
// (shared text, optional item line, card text) follows the two page shapes;
// placeholder substitution follows compose's own rules.

fn fixture(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/import");
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn jsonl(path: &str) -> Vec<Value> {
    fixture(path)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn doc<'a>(docs: &'a [Value], id: &str) -> &'a Value {
    &docs.iter().find(|d| d["id"] == id).unwrap()["data"]
}

#[test]
fn golden_database_plan_code_card() {
    let cards = jsonl("db-plan/cards.jsonl");
    let meta = jsonl("db-plan/meta.jsonl");
    let source = doc(&cards, "S2");
    let preamble = doc(&meta, "common")["text"].as_str().unwrap();

    let s = schema(
        "seed",
        json!({
            "title_en": {"type": "string", "x-role": "title_en"},
            "prompt": {"type": "string", "x-role": "prompt"},
            "brief": {"type": "string", "x-role": "summary"}
        }),
    );
    let mut card = Card::new(2, "S2", source["title"].as_str().unwrap());
    card.write_data_schema(
        "seed",
        &json!({
            "title_en": source["titleEn"],
            "prompt": source["prompt"],
            "brief": source["brief"]
        }),
    )
    .unwrap();
    let places = Placeholders {
        project: "seed",
        plan: "db",
        page_url: "https://cards.example/seed/S2",
        done_state: "done",
    };
    assert_eq!(
        compose(&card, &[&s], Some(preamble), &places),
        "Seed opening text for S2 seed card S2 (https://cards.example/seed/S2).\n\n\
         Item S2: seed card S2\n\n\
         Seed prompt S2."
    );
}

#[test]
fn golden_html_plan_cards() {
    let page: Value = serde_json::from_str(&fixture("html-plan/cards.json")).unwrap();
    let preamble = page["commonTemplate"].as_str().unwrap();
    let item = |code: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["code"] == code)
            .unwrap()
            .clone()
    };
    let s = schema(
        "seed",
        json!({"prompt": {"type": "string", "x-role": "prompt"}}),
    );
    let places = Placeholders {
        project: "seed",
        plan: "html",
        page_url: "https://cards.example/seed/B",
        done_state: "merged",
    };
    let card_of = |id: i64, source: &Value| {
        let mut card = Card::new(
            id,
            source["code"].as_str().unwrap(),
            source["title"].as_str().unwrap(),
        );
        card.write_data_schema("seed", &json!({"prompt": source["prompt"]}))
            .unwrap();
        card
    };

    // A working card: the shared opening, then the card's own text.
    let preambles = Preambles {
        preamble: Some(preamble),
        op_preamble: None,
    };
    let b = card_of(2, &item("B"));
    assert_eq!(
        compose(
            &b,
            &[&s],
            preambles.select(Some(PreambleKind::Preamble)),
            &places
        ),
        "種子共用開場：B　種子項目 B。\n- 種子規則一。\n- 種子規則二。\n\n\
         種子提示 B。\n- 種子項目一。\n- 種子項目二。"
    );

    // A reference card: its type sets no preamble, so only its own text.
    let a = card_of(1, &item("A"));
    assert_eq!(
        compose(&a, &[&s], preambles.select(None), &places),
        "種子參考文字 A。\n- 種子項目。"
    );
}

#[test]
fn a_blank_title_en_falls_back_to_the_card_title() {
    let s = with_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("extra", &json!({"english": "  ", "instruction": "{TITLE}"}))
        .unwrap();
    assert_eq!(
        compose(&card, &[&s], None, &places()),
        "Item K1: 卡片一\n\n卡片一"
    );
    card.write_data_schema(
        "extra",
        &json!({"english": " Card one ", "instruction": "{TITLE}"}),
    )
    .unwrap();
    assert_eq!(
        compose(&card, &[&s], None, &places()),
        "Item K1: Card one\n\nCard one"
    );
}

#[test]
fn leading_blank_lines_are_dropped_from_each_part() {
    let s = without_title_en();
    let mut card = Card::new(1, "K1", "卡片一");
    card.write_data_schema("plain", &json!({"instruction": "\n \t\r\n  Do it."}))
        .unwrap();
    assert_eq!(
        compose(&card, &[&s], Some("  \nShared."), &places()),
        "Shared.\n\n  Do it."
    );
}

#[test]
fn step_two_leaves_already_claimed_to_the_failure_list() {
    for text in [CODE_PROGRESS, OP_PROGRESS] {
        let step_two = text
            .split("2. ")
            .nth(1)
            .and_then(|s| s.split("3. ").next())
            .expect("a step 2 and a step 3");
        let step_two = step_two.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(step_two.contains("not_ready, stop"), "{step_two}");
        assert!(
            step_two.contains("for already_claimed, see below"),
            "{step_two}"
        );
    }
    assert!(ON_FAILURE.contains("already_claimed after your container restarted"));
}

#[test]
fn inbox_flags_are_optional_and_never_part_of_the_command() {
    for text in [CODE_PROGRESS, OP_PROGRESS] {
        assert!(text.contains(INBOX_FLAGS), "{text}");
        for line in text.lines().filter(|l| l.contains("{DONE_STATE}")) {
            assert!(
                !line.contains("--todo") && !line.contains("--ask"),
                "{line}"
            );
        }
    }
    assert!(INBOX_FLAGS.contains("none if nothing is"));
}
