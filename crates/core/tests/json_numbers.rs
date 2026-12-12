//! Numbers read from JSON keep the exact value of their text, so a number a client
//! reads and sends back unchanged compares equal to the one stored.

use serde_json::Value;

#[test]
fn a_number_reads_as_the_exact_value_of_its_text() {
    // Both read one unit in the last place off with serde_json's default parser.
    for text in ["985.6906946328695", "123456789.12345679"] {
        let read: Value = serde_json::from_str(text).unwrap();
        let exact: f64 = text.parse().unwrap();
        assert_eq!(read.as_f64(), Some(exact), "{text} read inexactly");
    }
}
