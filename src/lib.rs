#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

pub mod alert_machine;
pub mod cli;
pub mod error;
pub mod ledger;
pub mod sender;
pub mod store;
pub mod telemetry;

pub use error::{Result, SpineError};
pub use ledger::UsageLedger;
pub use store::SpineStore;
