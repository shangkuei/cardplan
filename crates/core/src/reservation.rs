//! Reserved numbers: the key that reserving, releasing, imports and `apply` compare.

use unicode_normalization::UnicodeNormalization;

/// The comparison key of a reserved number: NFKC, every whitespace character removed,
/// then upper case, so `s3c-57`, `S3c-57` and `Ｓ３ｃ－５７` name the same number.
/// `None` when nothing is left, since an empty key names no number.
pub fn normalize_key(value: &str) -> Option<String> {
    let key: String = value
        .nfkc()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect();
    (!key.is_empty()).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::normalize_key;

    #[test]
    fn the_key_folds_width_case_and_whitespace() {
        for (value, key) in [
            ("S3c-57", "S3C-57"),
            ("s3c-57", "S3C-57"),
            (" S3c - 57 ", "S3C-57"),
            ("P2-PLAN-46", "P2-PLAN-46"),
            ("dev-18", "DEV-18"),
            // Full-width letters, digits and hyphen-minus fold to ASCII under NFKC.
            ("Ｓ３ｃ－５７", "S3C-57"),
            // Tabs, newlines and the ideographic space are whitespace too.
            ("S3c\t-\n57\u{3000}", "S3C-57"),
            // Letters of any script are kept, upper-cased where they have a case.
            ("äpfel-1", "ÄPFEL-1"),
            ("編號-1", "編號-1"),
        ] {
            assert_eq!(normalize_key(value).as_deref(), Some(key), "{value:?}");
        }
    }

    #[test]
    fn variants_of_one_number_share_a_key() {
        let keys: Vec<_> = ["S3c-57", "s3C-57", "S3C - 57", "ｓ３ｃ-57"]
            .iter()
            .map(|v| normalize_key(v))
            .collect();
        assert!(keys.windows(2).all(|w| w[0] == w[1]), "{keys:?}");
    }

    #[test]
    fn an_empty_key_is_refused() {
        for value in ["", " ", "\t\n", "\u{3000}"] {
            assert_eq!(normalize_key(value), None, "{value:?}");
        }
    }
}
