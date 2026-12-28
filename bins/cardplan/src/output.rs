//! What the CLI prints: short lines for people, the server's JSON with `--json`, and
//! errors on stderr.

use crate::client::Failure;
use serde_json::Value;
use std::fmt::Arguments;
use std::io::{ErrorKind, Write};

/// `print!`, except that a closed pipe is not an error (see [`emit`]).
macro_rules! out {
    ($($arg:tt)*) => { $crate::output::stdout(format_args!($($arg)*)) };
}

/// `println!`, except that a closed pipe is not an error (see [`emit`]).
macro_rules! outln {
    ($($arg:tt)*) => { $crate::output::stdout(format_args!("{}\n", format_args!($($arg)*))) };
}

/// `eprintln!`, except that a closed pipe is not an error (see [`emit`]).
macro_rules! errln {
    ($($arg:tt)*) => { $crate::output::stderr(format_args!("{}\n", format_args!($($arg)*))) };
}

/// Prints on stdout; for `out!` and `outln!`.
pub fn stdout(text: Arguments) {
    emit(&mut std::io::stdout().lock(), "stdout", text);
}

/// Prints on stderr; for `errln!`.
pub fn stderr(text: Arguments) {
    emit(&mut std::io::stderr().lock(), "stderr", text);
}

/// Writes `text` to `to`. A closed pipe, as `cardplan … | head -1` leaves, is not an
/// error: the reader has what it wanted, and the command goes on to its own exit code
/// (a write may have been applied, or must still be kept). Any other error panics, as
/// `print!` does.
fn emit(to: &mut impl Write, name: &str, text: Arguments) {
    match to.write_fmt(text).and_then(|()| to.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => panic!("failed printing to {name}: {e}"),
        _ => {}
    }
}

/// Prints `value` as pretty JSON.
pub fn json(value: &Value) {
    outln!("{}", json_text(value));
}

/// `value` as pretty JSON, with each hidden character (see `hidden`) written as a
/// `\uXXXX` escape: the value stays the same, and nothing moves or hides text on a
/// terminal.
pub fn json_text(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        // A raw line break is the layout's: one inside a string is escaped already.
        if c == '\n' || !hidden(c) {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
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
/// that something was there. Tag characters stay only inside an emoji tag sequence
/// (a black flag, tags, and the cancel tag), as in subdivision flags.
pub fn clean(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == BLACK_FLAG {
            let tags = chars[i + 1..]
                .iter()
                .take_while(|c| ('\u{E0020}'..='\u{E007E}').contains(*c))
                .count();
            if tags > 0 && chars.get(i + 1 + tags) == Some(&CANCEL_TAG) {
                out.extend(&chars[i..i + tags + 2]);
                i += tags + 2;
                continue;
            }
        }
        out.push(if hidden(chars[i]) { '?' } else { chars[i] });
        i += 1;
    }
    out
}

const BLACK_FLAG: char = '\u{1F3F4}';
const CANCEL_TAG: char = '\u{E007F}';
const ZWJ: char = '\u{200D}';
const VS16: char = '\u{FE0F}';

/// Terminal columns `s` takes, cluster by cluster: East Asian wide characters and
/// emoji take two, and the characters that join or modify the one before take none:
/// combining marks, joiners and what they join, variation selectors, skin tones, tag
/// characters, and the second regional indicator of a flag. A pictograph drawn as
/// text that `VS16` or a skin tone asks to draw as emoji takes two, and so does a skin
/// tone on its own.
fn width(s: &str) -> usize {
    let mut total = 0;
    let mut last = 0; // the width of the cluster's base character
    let mut base_emoji = false; // the cluster's base is a pictograph
    let mut joined = false; // a ZWJ after a pictograph came last
    let mut flag_open = false; // an odd regional indicator came last
    for c in s.chars() {
        let mut w = char_width(c);
        if joined {
            // The pictograph a ZWJ joins draws inside the cluster.
            if pictograph(c) {
                w = 0;
            }
            joined = false;
        } else if c == ZWJ {
            joined = base_emoji;
        } else if is_skin_tone(c) && !base_emoji {
            w = 2; // a swatch on its own
        } else if (c == VS16 || is_skin_tone(c)) && last == 1 && base_emoji {
            // Either asks for the emoji form, which takes two columns.
            w = 1;
            last = 2;
        } else if ('\u{1F1E6}'..='\u{1F1FF}').contains(&c) {
            if flag_open {
                w = 0;
            }
            flag_open = !flag_open;
        }
        if !('\u{1F1E6}'..='\u{1F1FF}').contains(&c) {
            flag_open = false;
        }
        if w > 0 && c != VS16 && !is_skin_tone(c) {
            last = w;
            base_emoji = pictograph(c);
        }
        total += w;
    }
    total
}

fn is_skin_tone(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

/// Symbols and pictographs that can show as emoji: what a ZWJ joins and what VS16
/// widens.
fn pictograph(c: char) -> bool {
    matches!(u32::from(c), 0x2190..=0x2BFF | 0x1F000..=0x1FAFF)
}

/// One character's columns, without its neighbours.
fn char_width(c: char) -> usize {
    match u32::from(c) {
        // Combining marks (common scripts), joiners, variation selectors, Hangul
        // medial and final jamo, kana voicing marks, skin tones and tags.
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0900..=0x0902
        | 0x093A
        | 0x093C
        | 0x0941..=0x0948
        | 0x094D
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0981
        | 0x09BC
        | 0x09C1..=0x09C4
        | 0x09CD
        | 0x0E31
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x0EB1
        | 0x0EB4..=0x0EBC
        | 0x0EC8..=0x0ECE
        | 0x1160..=0x11FF
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200C..=0x200D
        | 0x20D0..=0x20FF
        | 0x3099..=0x309A
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF
        | 0xE0020..=0xE007F
        | 0xE0100..=0xE01EF => 0,
        // Narrow symbols inside the wide ranges below.
        0x303F | 0x1F321..=0x1F32C | 0x1F336 | 0x1F37D | 0x1F394..=0x1F39F => 1,
        0x1100..=0x115E
        | 0x231A..=0x231B
        | 0x23E9..=0x23EC
        | 0x23F0
        | 0x23F3
        | 0x25FD..=0x25FE
        | 0x2614..=0x2615
        | 0x2648..=0x2653
        | 0x267F
        | 0x2693
        | 0x26A1
        | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE
        | 0x26C4..=0x26C5
        | 0x26CE
        | 0x26D4
        | 0x26EA
        | 0x26F2..=0x26F5
        | 0x26FA
        | 0x26FD
        | 0x2705
        | 0x270A..=0x270B
        | 0x2728
        | 0x274C
        | 0x274E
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
    }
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
                | '\u{E0000}'..='\u{E00FF}'
                | '\u{E01F0}'..='\u{E0FFF}'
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

/// Prints a failure on stderr, cleaned: a message may name text a server wrote. An
/// unknown outcome has already printed its rerun line.
pub fn failure(failure: &Failure) {
    match failure {
        Failure::Local(message) => errln!("error: {}", clean(message)),
        Failure::Api { status, body } => {
            for line in api_error(*status, body) {
                errln!("{line}");
            }
        }
        Failure::Unknown | Failure::Replayed => {}
    }
}

/// The lines that say the server answered with an error, its text cleaned as in a cell.
fn api_error(status: u16, body: &Value) -> Vec<String> {
    let code = body.get("code").and_then(Value::as_str).unwrap_or("error");
    let message = body.get("message").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![clean(&format!("error: {status} {code}: {message}"))];
    if (300..400).contains(&status) {
        lines.push("the server answered with a redirect, which the CLI does not follow; check the server address (https://, or a path prefix)".into());
    }
    for key in ["detail", "current"] {
        if let Some(v) = body.get(key) {
            lines.push(clean(&format!("{key}: {v}")));
        }
    }
    if body.get("code").is_none() && !body.is_null() {
        lines.push(cell(body));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose every write fails.
    struct Failing(ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_pipe_is_not_an_error() {
        emit(
            &mut Failing(ErrorKind::BrokenPipe),
            "stdout",
            format_args!("x"),
        );
    }

    #[test]
    #[should_panic(expected = "failed printing to stdout")]
    fn any_other_print_error_still_stops_the_command() {
        emit(
            &mut Failing(ErrorKind::StorageFull),
            "stdout",
            format_args!("x"),
        );
    }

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
    fn an_error_answer_prints_cleaned() {
        let body = serde_json::json!({
            "code": "bad\x1b[2J",
            "message": "a\x1b]0;title\x07b\nc\u{202E}d 計畫",
            "detail": {"p\u{9b}": "q\u{200B}\x7f"},
            "current": "r\u{2066}",
        });
        assert_eq!(
            api_error(422, &body),
            [
                "error: 422 bad?[2J: a?]0;title?b?c?d 計畫",
                r#"detail: {"p?":"q??"}"#,
                r#"current: "r?""#,
            ]
        );
        // JSON without cardplan's `code`, as a gateway answers.
        assert_eq!(
            api_error(
                403,
                &serde_json::json!({"message": "no\x1b[8m", "x": "\u{9b}"})
            ),
            [
                "error: 403 error: no?[8m",
                r#"{"message":"no\u001b[8m","x":"?"}"#,
            ]
        );
    }

    #[test]
    fn json_escapes_hidden_characters_and_keeps_the_value() {
        let value = serde_json::json!({
            "k\u{202E}": "a\x1b\x7f\u{9b}\u{200B}\nb 計畫 🚀 👨\u{200D}👩",
            "tag": ["\u{E0041}"],
        });
        let text = json_text(&value);
        assert_eq!(
            text,
            concat!(
                "{\n",
                "  \"k\\u202e\": \"a\\u001b\\u007f\\u009b\\u200b\\nb 計畫 🚀 👨\u{200D}👩\",\n",
                "  \"tag\": [\n",
                "    \"\\udb40\\udc41\"\n",
                "  ]\n",
                "}"
            )
        );
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
    }

    #[test]
    fn emoji_take_two_columns_and_joiners_none() {
        assert_eq!(width("🚀"), 2);
        assert_eq!(width("☕"), 2);
        assert_eq!(width("👨\u{200D}👩"), 2);
        assert_eq!(width("e\u{0301}"), 1);
        assert_eq!(width("❤\u{FE0F}"), 2);
        assert_eq!(width("👨\u{200D}👩\u{200D}👧"), 2);
        assert_eq!(width("🇹🇼 計畫"), 7);
        assert_eq!(width("🇹🇼🇯🇵"), 4);
        assert_eq!(width("👍🏽"), 2);
        assert_eq!(width("☝🏽"), 2);
        assert_eq!(width("a🏽"), 3);
        assert_eq!(width("नमस्ते"), 4);
        assert_eq!(width("ที่นี่"), 2);
        assert_eq!(width("〿"), 1);
        // A ZWJ or VS16 outside emoji changes nothing.
        assert_eq!(width("क्\u{200D}ष"), 2);
        assert_eq!(width("a\u{FE0F}"), 1);
        let scotland = "🏴\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}";
        assert_eq!(width(scotland), 2);
        assert_eq!(clean(scotland), scotland);
        assert_eq!(clean("a\u{E0067}\u{E007F}"), "a??");
    }
}
