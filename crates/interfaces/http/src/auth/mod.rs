//! Request authentication for the `/v1` routes.

pub mod extractor;

pub use extractor::{Admin, Authenticated, Read, RequireScope, ScopeMarker, Write};
