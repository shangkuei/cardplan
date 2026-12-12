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

/// A JSON value as text: strings as they are, null as `-`; characters that would move
/// or hide text on a terminal print as `?`.
pub fn cell(value: &Value) -> String {
    let text = match value {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    clean(&text)
}

/// `s` with each hidden character (see `hidden`) replaced by `?`, so the reader sees
/// that something was there.
fn clean(s: &str) -> String {
    s.chars().map(|c| if hidden(c) { '?' } else { c }).collect()
}

/// Terminal columns `s` takes: East Asian wide characters (CJK, Hangul, full-width
/// forms) and emoji take two; joiners, variation selectors and combining marks take
/// none.
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match u32::from(c) {
            0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C..=0x200D
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF => 0,
            0x1100..=0x115E
            | 0x231A..=0x231B
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26F2..=0x26F5
            | 0x26FA..=0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x3163
            | 0x3165..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF
            | 0x1F200..=0x1F2FF
            | 0x1F300..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F7E0..=0x1F7EB
            | 0x1F900..=0x1FAFF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

/// Characters that move or hide text on a terminal: controls, line separators, and
/// the bidi, invisible and default-ignorable format characters. The zero-width
/// joiners and variation selectors stay: scripts and emoji sequences need them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180E}'
                | '\u{200B}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// `rows` under `headers`, in columns two spaces apart, one line each. Control
/// characters in a cell (a newline, an escape sequence) print as `?`.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|c| clean(c)).collect())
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
        // Soft hyphens, Hangul fillers and tag characters hide text too.
        let rows = vec![vec!["a\u{00AD}b\u{3164}c\u{E0041}d".to_owned()]];
        assert_eq!(table(&["T"], &rows), "T\na?b?c?d\n");
        assert_eq!(cell(&Value::String("v\x1b[1m".into())), "v?[1m");
    }

    #[test]
    fn emoji_take_two_columns_and_joiners_none() {
        assert_eq!(width("🚀"), 2);
        assert_eq!(width("☕"), 2);
        assert_eq!(width("👨\u{200D}👩"), 4);
        assert_eq!(width("e\u{0301}"), 1);
        assert_eq!(width("❤\u{FE0F}"), 1);
    }
}
