//! What the CLI prints: short lines for people, the server's JSON with `--json`, and
//! errors on stderr.

use crate::client::Failure;
use serde_json::Value;

/// Prints `value` as pretty JSON.
pub fn json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// A JSON value as text: strings as they are, null as `-`.
pub fn cell(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Prints a failure on stderr. An unknown outcome has already printed its rerun line.
pub fn failure(failure: &Failure) {
    match failure {
        Failure::Local(message) => eprintln!("error: {message}"),
        Failure::Api { status, body } => {
            let code = body.get("code").and_then(Value::as_str).unwrap_or("error");
            let message = body.get("message").and_then(Value::as_str).unwrap_or("");
            eprintln!("error: {status} {code}: {message}");
            if (300..400).contains(status) {
                eprintln!(
                    "the server answered with a redirect, which the CLI does not follow; check the server address (https://, or a path prefix)"
                );
            }
            for key in ["detail", "current"] {
                if let Some(v) = body.get(key) {
                    eprintln!("{key}: {v}");
                }
            }
            if body.get("code").is_none() && !body.is_null() {
                eprintln!("{}", cell(body));
            }
        }
        Failure::Unknown => {}
    }
}
