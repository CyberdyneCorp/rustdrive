//! Pyloros identity adapter (decision D5).
//!
//! - [`DiscoveryProbe`]: readiness probe on the issuer's `OpenID` discovery document.
//! - [`PylorosAuth`]: the `AuthPort` that verifies access tokens against the issuer's JWKS,
//!   with introspection as the fallback, and maps Pyloros claims to an `Identity`
//!   (see [`claims`] for the role-claim mapping).
//! - [`PylorosRebac`]: the `RebacPort` over Pyloros' relationship API (design D-2.1).

pub mod claims;
pub mod discovery;
pub mod introspect;
pub mod jwks;
pub mod rebac;
pub mod verify;

pub use claims::ClaimMapper;
pub use discovery::DiscoveryProbe;
pub use introspect::IntrospectionCredentials;
pub use rebac::{PylorosRebac, PylorosRebacConfig};
pub use verify::{PylorosAuth, PylorosConfig};
