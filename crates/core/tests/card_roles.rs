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
