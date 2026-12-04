//! Relationship delivery through the outbox (design D-2.4, decisions B3 and B4).
//!
//! - [`tuples`]: the relationships the tree and the drives imply, and [`enqueue`], which use
//!   cases call inside their unit of work.
//! - [`Relationships`]: synchronous delivery after the commit, with the [`Compensation`] a use
//!   case supplies for a failed write ([`undo`] holds the phase-1 operations' ones).
//! - [`OutboxRelay`]: the singleton that delivers what the request path left pending.
//! - [`RebacBackfill`]: the one-off singleton that writes the relationships of phase-1 data.

pub mod backfill;
pub mod delivery;
pub mod relay;
pub mod tuples;
pub mod undo;

#[cfg(test)]
mod tests;

pub use backfill::RebacBackfill;
pub use delivery::{Compensation, DeliveryTiming, GraphUndo, Relationships};
pub use relay::OutboxRelay;
pub use tuples::enqueue;
