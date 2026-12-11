use cardplan_core::card::Card;
use cardplan_core::schema::{Layer, Role, SchemaDef, merge};
use serde_json::{Value, json};

#[test]
fn roles_are_read_by_role_not_by_field_name() {
    let def = SchemaDef::parse(
        &json!({"properties": {
            "instruction": {"type": "string", "x-role": "prompt"},
            "questions": {"type": "array", "items": {"type": "string"}, "x-role": "asks"},
            "blank": {"type": "string", "x-role": "summary"},
            "none": {"type": "array", "items": {"type": "string"}, "x-role": "settled"},
            "plain": {"type": "string"}
        }}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let other = SchemaDef::parse(
        &json!({"properties": {"m": {"type": "string", "x-role": "model"}}}),
        Layer::Project,
        &[],
    )
    .unwrap();
    let extra = merge("extra", Some(&def), None).unwrap();
    let gone = merge("gone", Some(&other), None).unwrap();
    let mut card = Card::new(1, "K1", "t");
    card.write_data_schema(
        "extra",
        &json!({"instruction": "Do it", "questions": ["Which?"], "blank": "", "none": [], "plain": "x"}),
    ).unwrap();
    card.write_data_schema("gone", &json!({"m": "opus"}))
        .unwrap();
    card.write_data_schema("gone", &Value::Null).unwrap();

    let roles = card.roles(&[&extra, &gone]);
    assert_eq!(
        roles.into_iter().collect::<Vec<_>>(),
        vec![
            (Role::Prompt, json!("Do it")),
            (Role::Asks, json!(["Which?"]))
        ]
    );
}

#[test]
fn the_first_schema_keeps_a_role_used_twice() {
    let a = merge(
        "first",
        Some(
            &SchemaDef::parse(
                &json!({"properties": {"p": {"type": "string", "x-role": "prompt"}}}),
                Layer::Project,
                &[],
            )
            .unwrap(),
        ),
        None,
    )
    .unwrap();
    let b = merge(
        "second",
        Some(
            &SchemaDef::parse(
                &json!({"properties": {"q": {"type": "string", "x-role": "prompt"}}}),
                Layer::Project,
                &[],
            )
            .unwrap(),
        ),
        None,
    )
    .unwrap();
    let mut card = Card::new(1, "K1", "t");
    card.write_data_schema("first", &json!({"p": "one"}))
        .unwrap();
    card.write_data_schema("second", &json!({"q": "two"}))
        .unwrap();
    assert_eq!(card.roles(&[&a, &b])[&Role::Prompt], json!("one"));
    assert_eq!(card.roles(&[&b, &a])[&Role::Prompt], json!("two"));
}

#[test]
fn an_empty_first_value_still_owns_the_role() {
    let a = merge(
        "first",
        Some(
            &SchemaDef::parse(
                &json!({"properties": {"p": {"type": "string", "x-role": "prompt"}}}),
                Layer::Project,
                &[],
            )
            .unwrap(),
        ),
        None,
    )
    .unwrap();
    let b = merge(
        "second",
        Some(
            &SchemaDef::parse(
                &json!({"properties": {"q": {"type": "string", "x-role": "prompt"}}}),
                Layer::Project,
                &[],
            )
            .unwrap(),
        ),
        None,
    )
    .unwrap();
    let mut card = Card::new(1, "K1", "t");
    card.write_data_schema("first", &json!({"p": ""})).unwrap();
    card.write_data_schema("second", &json!({"q": "two"}))
        .unwrap();
    assert!(card.roles(&[&a, &b]).is_empty());
}
