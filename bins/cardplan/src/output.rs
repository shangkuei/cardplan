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

/// Terminal columns `s` takes: East Asian wide characters (CJK, Hangul, full-width
/// forms) take two.
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match u32::from(c) {
            0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1FAFF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

/// Characters that move or hide text on a terminal: controls, line separators, and
/// the bidi and invisible format characters. The zero-width joiners stay: scripts
/// and emoji sequences need them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// `rows` under `headers`, in columns two spaces apart, one line each. Control
/// characters in a cell (a newline, an escape sequence) print as `?`.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| {
                    c.chars()
                        .map(|ch| if hidden(ch) { '?' } else { ch })
                        .collect()
                })
                .collect()
        })
        .collect();
    let mut widths: Vec<usize> = headers.iter().map(|h| width(h)).collect();
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(width(cell));
        }
    }
    let line = |cells: Vec<&str>| {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c}{}", " ".repeat(w - width(c))))
            .collect();
        format!("{}\n", padded.join("  ").trim_end())
    };
    let mut out = line(headers.to_vec());
    for row in &rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_pads_each_column_to_its_widest_cell() {
        let rows = vec![
            vec!["round4".to_owned(), "示範".to_owned(), "-".to_owned()],
            vec!["r".to_owned(), "a longer title".to_owned(), "x".to_owned()],
        ];
        assert_eq!(
            table(&["PLAN", "TITLE", "S"], &rows),
            "PLAN    TITLE           S\nround4  示範            -\nr       a longer title  x\n"
        );
        let rows = vec![vec!["a\x1b[2J\nb\u{202E}c\u{200D}d".to_owned()]];
        assert_eq!(table(&["T"], &rows), "T\na?[2J?b?c\u{200D}d\n");
    }
}
