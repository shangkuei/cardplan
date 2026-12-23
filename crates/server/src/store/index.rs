//! The derived card index.

use serde_json::Value;

/// One row of the derived index.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IndexRow {
    /// Dotted path, such as `plan.lane`.
    pub path: String,
    /// Value as normalized text.
    pub value: String,
}

/// Computes a card's index rows: lane, phase, link targets, merge target and the given
/// indexed data and plugin field paths (`schema.field`). Arrays give one row per distinct element;
/// null and missing values give none. Sorted.
pub fn index_rows(fields: &Value, indexed: &[String]) -> Vec<IndexRow> {
    let mut rows = Vec::new();
    let mut push = |path: &str, v: &Value| {
        let mut add = |v: &Value| {
            if let Some(value) = normalize(v) {
                rows.push(IndexRow {
                    path: path.to_owned(),
                    value,
                });
            }
        };
        match v {
            Value::Array(items) => items.iter().for_each(&mut add),
            v => add(v),
        }
    };
    for path in ["plan.lane", "plan.phase"] {
        push(path, at(fields, path));
    }
    // Card references are integer ids; anything else is not indexed.
    let card_id = |v: &Value| card_ref(v).map_or(Value::Null, Value::from);
    push(
        "lifecycle.merged_into",
        &card_id(at(fields, "lifecycle.merged_into")),
    );
    if let Some(items) = fields.pointer("/links/items").and_then(Value::as_array) {
        for item in items {
            if let Some(kind @ ("start" | "finish")) = item.get("kind").and_then(Value::as_str) {
                push(
                    &format!("links.{kind}"),
                    &card_id(item.get("to").unwrap_or(&Value::Null)),
                );
            }
        }
    }
    for path in indexed {
        push(path, at(fields, path));
    }
    rows.sort();
    rows.dedup();
    rows
}

fn at<'a>(fields: &'a Value, path: &str) -> &'a Value {
    let mut v = fields;
    for key in path.split('.') {
        v = v.get(key).unwrap_or(&Value::Null);
    }
    v
}

/// Text form of a scalar: strings as is, booleans as `true`/`false`, numbers in canonical
/// decimal so `1` and `1.0` match. `None` for null and non-scalars.
pub fn normalize(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(0.0)) => "0".to_owned(),
            (_, _, Some(f)) if f.fract() == 0.0 => format!("{f:.0}"),
            (_, _, Some(f)) => f.to_string(),
            _ => n.to_string(),
        }),
        _ => None,
    }
}

/// A card id stored in fields: an integer, or a number with no fraction that an `f64`
/// holds exactly. Reads and the index use this one rule.
pub fn card_ref(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15)
            .map(|f| f as i64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_are_canonical_decimals() {
        let n = |v: Value| normalize(&v).unwrap();
        assert_eq!(n(json!(1)), n(json!(1.0)));
        assert_eq!(n(json!(1.0)), "1");
        assert_eq!(n(json!(-0.0)), "0");
        assert_eq!(n(json!(2.5)), "2.5");
        let big = json!({"links": {"items": [{"to": 9007199254740993i64, "kind": "start"}]}});
        assert_eq!(index_rows(&big, &[])[0].value, "9007199254740993");
        assert_eq!(
            n(json!(1152921504606846976u64)),
            n(json!(1152921504606846976.0))
        );
        assert_eq!(n(json!(true)), "true");
        assert_eq!(normalize(&Value::Null), None);
        assert_eq!(normalize(&json!({"a": 1})), None);
    }

    #[test]
    fn rows_cover_builtin_paths_and_indexed_fields() {
        let fields = json!({
            "plan": {"lane": "ui", "phase": null},
            "lifecycle": {"merged_into": 7.0},
            "links": {"items": [{"to": 3, "kind": "start"}, {"to": 3, "kind": "start"},
                                {"to": 4, "kind": "finish"}, {"to": 5, "kind": "other"},
                                {"to": 3.5, "kind": "start"}, {"to": "6x", "kind": "finish"},
                                {"to": [8], "kind": "start"}]},
            "x": {"tags": ["b", "a", "b", null], "n": 1.0, "skip": 3}
        });
        let rows: Vec<_> = index_rows(&fields, &["x.tags".into(), "x.n".into(), "x.none".into()])
            .into_iter()
            .map(|r| format!("{}={}", r.path, r.value))
            .collect();
        assert_eq!(
            rows,
            [
                "lifecycle.merged_into=7",
                "links.finish=4",
                "links.start=3",
                "plan.lane=ui",
                "x.n=1",
                "x.tags=a",
                "x.tags=b"
            ]
        );
    }
}
