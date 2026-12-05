//! Dead properties (task 3.3, decision C11 of D-4a.6): PROPPATCH and PROPFIND of properties
//! outside the DAV: namespace read and write the `dav.props` metadata namespace through the
//! phase-3 metadata use case, keyed by `{namespace}local-name`, with
//! `MetadataWriter::Protocol(Protocol::Dav)`; writes honor locks like every other write.
//!
//! Owned by W2-DAV.

#![allow(
    clippy::unused_async,
    reason = "the bodies are stubs until W2-DAV lands; the signatures are final (C17)"
)]

use axum::http::StatusCode;
use dav_server::davpath::DavPath;
use dav_server::fs::{DavProp, FsError, FsResult};
use rustdrive_application::Services;
use rustdrive_application::credentials::Principal;

/// The key a dead property is stored under in `dav.props`.
pub fn key(prop: &DavProp) -> String {
    format!(
        "{{{}}}{}",
        prop.namespace.as_deref().unwrap_or_default(),
        prop.name
    )
}

/// The dead properties of the node at `path` (with their values when `do_content`).
pub async fn get_props(
    _services: &Services,
    _principal: &Principal,
    _path: &DavPath,
    _do_content: bool,
) -> FsResult<Vec<DavProp>> {
    Err(FsError::NotImplemented)
}

/// Sets (`true`) or removes (`false`) each property; the status of each.
pub async fn patch_props(
    _services: &Services,
    _principal: &Principal,
    _path: &DavPath,
    _patch: Vec<(bool, DavProp)>,
) -> FsResult<Vec<(StatusCode, DavProp)>> {
    Err(FsError::NotImplemented)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_clark_notation() {
        let prop = DavProp {
            name: "color".into(),
            prefix: Some("x".into()),
            namespace: Some("urn:example".into()),
            xml: None,
        };
        assert_eq!(key(&prop), "{urn:example}color");
    }
}
