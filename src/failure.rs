//! Persistent operator-actionable faults. Preserve the original error chain for diagnostics.
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inhibit {
    Pairing,
    RadioSettings,
}

impl fmt::Display for Inhibit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pairing => "pairing unavailable, check bluetooth status or run setup",
            Self::RadioSettings => {
                "radio configuration rejected, check fixed memory and TX settings"
            }
        })
    }
}
impl std::error::Error for Inhibit {}
