//! D04 returns only counts. Never expose the body, id or database error.
use super::Error;
use crate::mapping::devices::receipts::{ReceiptError, ReceiptStats};

impl From<ReceiptError> for Error {
    fn from(error: ReceiptError) -> Self {
        eprintln!("D04: {error}");
        match error {
            ReceiptError::MissingToolBodies { .. } => Self::Integrity,
            ReceiptError::Source => Self::Source,
        }
    }
}

pub(super) fn report(stats: ReceiptStats) {
    eprintln!(
        "D04 device_calls superseded_receipts={}",
        stats.superseded_receipts
    );
}
