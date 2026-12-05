//! Dead properties (task 3.3, decision C11 of D-4a.6): PROPPATCH and PROPFIND of properties
//! dav-server does not keep itself read and write the `dav.props` metadata namespace through
//! the phase-3 metadata use case, with `MetadataWriter::Protocol(Protocol::Dav)`. Writes honor
//! locks like every other write. Live properties stay read-only (dav-server's own answer).
//!
//! The document maps each property's Clark-notation key (`{urn:example}color`) to the property
//! element as the client sent it, so PROPFIND returns exactly what PROPPATCH stored. A
//! PROPPATCH is one merge patch: all of its changes apply, or none.
//!
//! `PROPFIND` with `Depth: infinity` is refused before dav-server runs, with `403` and the
//! `propfind-finite-depth` precondition (RFC 4918 section 9.1), to bound its cost.

use axum::extract::Request;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use dav_server::davpath::DavPath;
use dav_server::fs::DavProp;
use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::metadata::{self, Change, WriteMetadata};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{Access, MetadataWriter, Node, Protocol};
use serde_json::{Map, Value};

use crate::fs::node_at;

/// The namespace dead properties live in.
pub const NAMESPACE: &str = "dav.props";

const FINITE_DEPTH: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
<D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>\n";

/// The key a dead property is stored under in `dav.props`.
pub fn key(prop: &DavProp) -> String {
    format!(
        "{{{}}}{}",
        prop.namespace.as_deref().unwrap_or_default(),
        prop.name
    )
}

/// The property a key names, without its value.
fn prop_of(key: &str) -> Option<DavProp> {
    let (namespace, name) = key.strip_prefix('{')?.split_once('}')?;
    Some(DavProp {
        name: name.to_owned(),
        prefix: None,
        namespace: (!namespace.is_empty()).then(|| namespace.to_owned()),
        xml: None,
    })
}

/// `403` with `propfind-finite-depth` for a `PROPFIND` with `Depth: infinity`.
pub fn refuse_infinite_depth(req: &Request) -> Option<Response> {
    let infinite = req
        .headers()
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("infinity"));
    if req.method().as_str() != "PROPFIND" || !infinite {
        return None;
    }
    let mut res = (StatusCode::FORBIDDEN, FINITE_DEPTH).into_response();
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    Some(res)
}

/// Whether `path` can hold dead properties: every node, not the bucket list at `/`.
pub fn have_props(principal: &Principal, path: &DavPath) -> bool {
    let top = path.as_bytes().iter().all(|b| *b == b'/');
    principal.scope.root.is_some() || !top
}

/// The dead properties of the node at `path` (with their values when `do_content`).
pub async fn get_props(
    services: &Services,
    principal: &Principal,
    path: &DavPath,
    do_content: bool,
) -> Result<Vec<DavProp>, AppError> {
    let node = node_at(services, principal, path, Access::Read, "dav.propfind").await?;
    let doc = stored(services, principal, &node).await?;
    Ok(doc
        .iter()
        .filter_map(|(key, value)| {
            let mut prop = prop_of(key)?;
            if do_content {
                prop.xml = Some(value.as_str()?.as_bytes().to_vec());
            }
            Some(prop)
        })
        .collect())
}

/// The element of one dead property; 404 when the node has none of that name.
pub async fn get_prop(
    services: &Services,
    principal: &Principal,
    path: &DavPath,
    prop: DavProp,
) -> Result<Vec<u8>, AppError> {
    let node = node_at(services, principal, path, Access::Read, "dav.propfind").await?;
    let doc = stored(services, principal, &node).await?;
    doc.get(&key(&prop))
        .and_then(Value::as_str)
        .map(|xml| xml.as_bytes().to_vec())
        .ok_or_else(AppError::not_found)
}

/// The node's `dav.props` document; empty when it has none.
async fn stored(
    services: &Services,
    principal: &Principal,
    node: &Node,
) -> Result<Map<String, Value>, AppError> {
    match metadata::get_metadata(services, &principal.ctx, node.id, NAMESPACE).await {
        Ok(entry) => Ok(entry.doc.as_map().clone()),
        Err(err) if err.code() == ErrorCode::NotFound => Ok(Map::new()),
        Err(err) => Err(err),
    }
}

/// Sets (`true`) or removes (`false`) each property in one write; the status of each.
pub async fn patch_props(
    services: &Services,
    principal: &Principal,
    path: &DavPath,
    updates: Vec<(bool, DavProp)>,
) -> Result<Vec<(StatusCode, DavProp)>, AppError> {
    let node = node_at(services, principal, path, Access::Write, "dav.proppatch").await?;
    let mut changes = Map::new();
    for (set, prop) in &updates {
        let value = match (&prop.xml, set) {
            (Some(xml), true) => Value::String(String::from_utf8_lossy(xml).into_owned()),
            _ => Value::Null,
        };
        changes.insert(key(prop), value);
    }
    let cmd = WriteMetadata {
        node: node.id,
        namespace: NAMESPACE.to_owned(),
        writer: MetadataWriter::Protocol(Protocol::Dav),
        change: Change::Merge(Value::Object(changes)),
    };
    let status = match metadata::write_metadata(services, &principal.ctx, cmd, |_| Ok(())).await {
        Ok(_) => StatusCode::OK,
        Err(err) => refused_status(&err).ok_or(err)?,
    };
    Ok(updates
        .into_iter()
        .map(|(_, prop)| (status, DavProp { xml: None, ..prop }))
        .collect())
}

/// The per-property status of a refused write; `None` for a failure the whole request reports
/// (an unavailable dependency, a lock).
fn refused_status(err: &AppError) -> Option<StatusCode> {
    match err.code() {
        ErrorCode::Forbidden | ErrorCode::InsufficientScope => Some(StatusCode::FORBIDDEN),
        ErrorCode::PayloadTooLarge => Some(StatusCode::INSUFFICIENT_STORAGE),
        ErrorCode::InvalidRequest | ErrorCode::SchemaViolation | ErrorCode::Conflict => {
            Some(StatusCode::CONFLICT)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::*;

    fn prop(namespace: Option<&str>, name: &str) -> DavProp {
        DavProp {
            name: name.into(),
            prefix: Some("x".into()),
            namespace: namespace.map(str::to_owned),
            xml: None,
        }
    }

    #[test]
    fn keys_are_clark_notation_and_parse_back() {
        let color = prop(Some("urn:example"), "color");
        assert_eq!(key(&color), "{urn:example}color");
        let back = prop_of(&key(&color)).unwrap();
        assert_eq!(back.namespace.as_deref(), Some("urn:example"));
        assert_eq!(back.name, "color");
        let bare = prop_of(&key(&prop(None, "plain"))).unwrap();
        assert_eq!(bare.namespace, None);
        assert!(prop_of("no-braces").is_none());
    }

    #[test]
    fn only_propfind_with_infinite_depth_is_refused() {
        let req = |method: &str, depth: &str| {
            Request::builder()
                .method(method)
                .header("depth", depth)
                .body(Body::empty())
                .unwrap()
        };
        let refused = refuse_infinite_depth(&req("PROPFIND", "Infinity")).unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(refuse_infinite_depth(&req("PROPFIND", "1")).is_none());
        assert!(refuse_infinite_depth(&req("COPY", "infinity")).is_none());
    }

    #[test]
    fn locks_and_outages_are_not_per_property_answers() {
        let locked = AppError::new(ErrorCode::Locked, "locked");
        assert_eq!(refused_status(&locked), None);
        assert_eq!(refused_status(&AppError::unavailable("db")), None);
        assert_eq!(
            refused_status(&AppError::forbidden("no")),
            Some(StatusCode::FORBIDDEN)
        );
    }
}
