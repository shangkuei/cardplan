//! cardplan core library.

pub mod card;
pub mod content;
pub mod error;
pub mod import;
pub mod module;
pub mod prompt;
pub mod readiness;
pub mod reservation;
pub mod schema;
pub mod status;
pub mod workflow;

/// The crate version, so clients and the server can report what they were built with.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
