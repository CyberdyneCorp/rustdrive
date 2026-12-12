//! The tenant-admin area of [`crate::remote::Remote`] (decisions K6 and K9): the calls of the
//! Admin section's screens (`screens/admin/`). Everything of the area lives in this directory:
//!
//! - this trait, one method per call, each with a default body returning the module's
//!   `unsupported("<method>")`, so test doubles that cover other areas keep compiling;
//! - `types.rs`: the view models the screens see (never `rustdrive-api-types`);
//! - `fake.rs`: the in-memory answers, stored in [`fake::FakeAdmin`], with each call recorded as
//!   a [`fake::AdminCall`] and the demo install's data in [`fake::demo`];
//! - `http.rs`: the REST implementation over `rustdrive_client::Client`.

pub mod fake;
mod http;
pub mod types;

use async_trait::async_trait;

/// The tenant-admin calls. The server enforces every permission, role and scope; a refusal is
/// a [`crate::remote::RemoteError::Forbidden`].
#[async_trait]
pub trait AdminRemote: Send + Sync {}
