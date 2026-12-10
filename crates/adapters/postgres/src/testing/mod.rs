//! Test-only instruments for other crates' tests, behind the `testing` feature; production
//! builds do not compile them.

pub mod acquire_probe;

pub use acquire_probe::{AcquireCounter, AcquireWindow, Acquisitions};
