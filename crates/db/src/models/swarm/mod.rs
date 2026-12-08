//! Managed board execution and the agent exposure ledger.
pub mod acts;
pub mod approvals;
pub mod boards;
pub mod budgets;
pub mod dependencies;
pub mod domain;
pub mod exposures;
pub mod items;
pub mod leases;
mod receipts;
pub mod reports;
pub mod tasks;

pub use domain::SwarmError;
pub use exposures::Committed;

pub fn now_ms(now: crate::Timestamp) -> i64 {
    (now.as_microsecond() / 1000).max(0)
}

#[cfg(test)]
mod tests;
