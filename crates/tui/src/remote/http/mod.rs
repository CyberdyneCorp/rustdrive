//! [`Remote`](super::Remote) over the REST API with `rustdrive_client::Client` (decision
//! D-4c.7 C3), one file per area: `content.rs` (preview) and `sharing.rs` (share modal). Each
//! area's functions take a client that already carries the session's token and organization.

pub mod content;
pub mod sharing;
