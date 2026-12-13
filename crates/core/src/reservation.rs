//! Reserved numbers: the key every reserved number is compared by.

use unicode_normalization::UnicodeNormalization;

/// The comparison key of a reserved number: NFKC, every whitespace character removed,
/// then upper case, so `rx9-57`, `Rx9-57` and `Ｒｘ９－５７` name the same number.
/// Each character is lower-cased before it is upper-cased, so case variants that
/// upper-case differently (`ẞ` and `ß`) meet, and the result is put through NFKC again,
/// since upper-casing can leave a decomposed sequence. `None` when nothing is left, since
/// an empty key names no number.
pub fn normalize_key(value: &str) -> Option<String> {
    let upper: String = value
        .nfkc()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .collect();
    let key: String = upper.nfkc().collect();
    (!key.is_empty()).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::normalize_key;

    #[test]
    fn the_key_folds_width_case_and_whitespace() {
        for (value, key) in [
            ("Rx9-57", "RX9-57"),
            ("rx9-57", "RX9-57"),
            (" Rx9 - 57 ", "RX9-57"),
            ("Q1-TASK-46", "Q1-TASK-46"),
            ("hw-18", "HW-18"),
            // Full-width letters, digits and hyphen-minus fold to ASCII under NFKC.
            ("Ｒｘ９－５７", "RX9-57"),
            // Tabs, newlines and the ideographic space are whitespace too.
            ("Rx9\t-\n57\u{3000}", "RX9-57"),
            // Letters of any script are kept, upper-cased where they have a case.
            ("äpfel-1", "ÄPFEL-1"),
            ("編號-1", "編號-1"),
        ] {
            assert_eq!(normalize_key(value).as_deref(), Some(key), "{value:?}");
        }
    }

    #[test]
    fn variants_of_one_number_share_a_key() {
        let keys: Vec<_> = ["Rx9-57", "rX9-57", "RX9 - 57", "ｒｘ９-57"]
            .iter()
            .map(|v| normalize_key(v))
            .collect();
        assert!(keys.windows(2).all(|w| w[0] == w[1]), "{keys:?}");
    }

    #[test]
    fn case_variants_that_upper_case_differently_share_a_key() {
        // The capital sharp s and the small one.
        assert_eq!(normalize_key("STRAẞE-1"), normalize_key("straße-1"));
        // A letter that upper-cases into a decomposed sequence, and its canonical
        // equivalent.
        assert_eq!(
            normalize_key("\u{0390}-1"),
            normalize_key("\u{03aa}\u{0301}-1")
        );
        assert_eq!(normalize_key("straße-1").as_deref(), Some("STRASSE-1"));
    }

    #[test]
    fn a_key_is_its_own_key() {
        for value in [
            "Rx9-57",
            "ｒｘ９ - 57",
            "STRAẞE-1",
            "straße-1",
            "\u{0390}-1",
            "\u{03aa}\u{0301}-1",
            "ﬁ-2",
        ] {
            let key = normalize_key(value).unwrap();
            assert_eq!(
                normalize_key(&key).as_deref(),
                Some(key.as_str()),
                "{value:?}"
            );
        }
    }

    #[test]
    fn an_empty_key_is_refused() {
        for value in ["", " ", "\t\n", "\u{3000}"] {
            assert_eq!(normalize_key(value), None, "{value:?}");
        }
    }
}
