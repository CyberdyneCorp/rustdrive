//! Pyloros identity adapter (decision D5).
//!
//! - [`DiscoveryProbe`]: readiness probe on the issuer's `OpenID` discovery document.
//! - [`PylorosAuth`]: the `AuthPort` that verifies access tokens against the issuer's JWKS,
//!   with introspection as the fallback, and maps Pyloros claims to an `Identity`
//!   (see [`claims`] for the role-claim mapping).
//!
//! The `ReBAC` client arrives in phase 2.

pub mod claims;
pub mod discovery;
pub mod introspect;
pub mod jwks;
pub mod verify;

pub use claims::ClaimMapper;
pub use discovery::DiscoveryProbe;
pub use introspect::IntrospectionCredentials;
pub use verify::{PylorosAuth, PylorosConfig};
