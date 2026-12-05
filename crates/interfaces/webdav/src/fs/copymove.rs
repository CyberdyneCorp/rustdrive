//! MOVE and COPY, answered here rather than by dav-server.
//!
//! dav-server trashes an existing destination (member by member for a folder) before it calls
//! the filesystem's `rename` or `copy`, so a request Rustdrive then refuses (across drives, the
//! credential's own folder, into the source's own subtree, a lock) would already have trashed
//! it. It also copies a folder as `create_dir` plus one copy per file, which loses the
//! folder's confidential flag and is not one step. So the whole request is checked first, and
//! only then is an overwritten destination trashed (as one trash entry, like DELETE) and the
//! move or copy run as one use-case call: `update_node` for MOVE (the node keeps its ID),
//! `copy_node` for COPY (a folder with its subtree and its confidential flag, sharing blobs).
//!
//! What is still checked only by the use case after the destination is trashed: a nesting
//! limit the moved or copied subtree would pass, and changes made concurrently.
//!
//! Lock tokens: the request's lock system (when there is one) must accept the `If` header's
//! state tokens for the source (MOVE) and the destination, as dav-server checks them;
//! the lock checks of the use cases run too, before anything changes.

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use dav_server::davpath::DavPath;
use dav_server::ls::DavLockSystem;
use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::tree::{self, CopyNode, CreateFolder, UpdateNode};
use rustdrive_application::usecases::{access, locks, object_paths};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{Access, DriveId, Node, NodeId, NodeKind, NodeName};

use super::locate::{Location, locate, node_at};
use super::tree::keep_scope_root;
use crate::handler::{PREFIX, error_response};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Move,
    Copy,
}

impl Kind {
    fn operation(self) -> &'static str {
        match self {
            Self::Move => "dav.move",
            Self::Copy => "dav.copy",
        }
    }
}

/// A MOVE or COPY request, read from its headers.
#[derive(Debug, Clone)]
pub struct CopyMove {
    kind: Kind,
    source: DavPath,
    dest: DavPath,
    overwrite: bool,
    /// `Depth: infinity` (the default); only COPY may say `0`.
    deep: bool,
    tokens: Vec<String>,
}

/// Why a request is refused: a status of its own or a use-case error.
#[derive(Debug)]
enum Refusal {
    Status(StatusCode),
    App(AppError),
}

impl From<AppError> for Refusal {
    fn from(err: AppError) -> Self {
        Self::App(err)
    }
}

/// Where the source goes: the folder (in `drive`) and the name, and the node it replaces.
struct Target {
    parent: NodeId,
    drive: DriveId,
    name: NodeName,
    existing: Option<Node>,
}

impl CopyMove {
    /// The MOVE or COPY `req` asks for; `None` for any other method, `Err` for malformed
    /// headers (`400`, or `502` for a destination outside `/dav`).
    pub fn of(req: &Request) -> Option<Result<Self, StatusCode>> {
        let kind = match req.method().as_str() {
            "MOVE" => Kind::Move,
            "COPY" => Kind::Copy,
            _ => return None,
        };
        Some(Self::parse(kind, req.uri().path(), req.headers()))
    }

    fn parse(kind: Kind, path: &str, headers: &HeaderMap) -> Result<Self, StatusCode> {
        let deep = match header(headers, "depth")? {
            None => true,
            Some(d) if d.eq_ignore_ascii_case("infinity") => true,
            Some("0") if kind == Kind::Copy => false,
            Some(_) => return Err(StatusCode::BAD_REQUEST),
        };
        let overwrite = match header(headers, "overwrite")? {
            None | Some("T" | "t") => true,
            Some("F" | "f") => false,
            Some(_) => return Err(StatusCode::BAD_REQUEST),
        };
        Ok(Self {
            kind,
            source: dav_path(path).ok_or(StatusCode::BAD_REQUEST)?,
            dest: destination(headers)?,
            overwrite,
            deep,
            tokens: submitted_tokens(headers),
        })
    }
}

/// The trimmed value of header `name`; `400` when it is not visible ASCII.
fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, StatusCode> {
    headers
        .get(name)
        .map(|v| v.to_str().map(str::trim))
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)
}

/// A request path below `/dav`, percent-decoded and normalized as dav-server does.
fn dav_path(path: &str) -> Option<DavPath> {
    let mut path = DavPath::new(path).ok()?;
    path.set_prefix(PREFIX).ok()?;
    Some(path)
}

/// The `Destination` header: a path or an absolute URL, which must name something below
/// `/dav` (else `502`, RFC 4918 section 9.8.5).
fn destination(headers: &HeaderMap) -> Result<DavPath, StatusCode> {
    let value = header(headers, "destination")?.ok_or(StatusCode::BAD_REQUEST)?;
    let uri: Uri = value.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut path = DavPath::new(uri.path()).map_err(|_| StatusCode::BAD_REQUEST)?;
    path.set_prefix(PREFIX)
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(path)
}

/// The state tokens of the `If` header (every coded URL inside a list), as dav-server
/// collects them for its lock checks.
fn submitted_tokens(headers: &HeaderMap) -> Vec<String> {
    let Ok(Some(value)) = header(headers, "if") else {
        return Vec::new();
    };
    value
        .split('(')
        .skip(1)
        .filter_map(|list| list.split(')').next())
        .flat_map(str::split_whitespace)
        .filter_map(|word| word.strip_prefix('<')?.strip_suffix('>'))
        .filter(|token| token.contains(':'))
        .map(str::to_owned)
        .collect()
}

/// Answers the request: `201` for a new destination, `204` for a replaced one.
pub async fn copy_or_move(
    s: &Services,
    principal: &Principal,
    lock_system: Option<&dyn DavLockSystem>,
    req: CopyMove,
) -> Response {
    match execute(s, principal, lock_system, &req).await {
        Ok(status) | Err(Refusal::Status(status)) => status.into_response(),
        Err(Refusal::App(err)) => refusal(&err),
    }
}

async fn execute(
    s: &Services,
    principal: &Principal,
    lock_system: Option<&dyn DavLockSystem>,
    req: &CopyMove,
) -> Result<StatusCode, Refusal> {
    check_tokens(lock_system, req).await?;
    let needed = match req.kind {
        Kind::Move => Access::Write,
        Kind::Copy => Access::Read,
    };
    let source = node_at(s, principal, &req.source, needed, req.kind.operation()).await?;
    let target = target(s, principal, req).await?;
    check_paths(req, principal, &source, &target)?;
    check_writable(s, principal, req.kind, &source, &target).await?;
    let replaced = target.existing.is_some();
    if let Some(existing) = &target.existing {
        tree::trash_node(s, &principal.ctx, existing.id).await?;
    }
    match req.kind {
        Kind::Move => move_node(s, principal, &source, &target).await?,
        Kind::Copy => copy(s, principal, &source, &target, req.deep).await?,
    }
    Ok(if replaced {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CREATED
    })
}

/// The lock system accepts the submitted tokens for what the request changes (`423`).
async fn check_tokens(
    lock_system: Option<&dyn DavLockSystem>,
    req: &CopyMove,
) -> Result<(), Refusal> {
    let Some(ls) = lock_system else {
        return Ok(());
    };
    let changed = match req.kind {
        Kind::Move => [Some(&req.source), Some(&req.dest)],
        Kind::Copy => [None, Some(&req.dest)],
    };
    for path in changed.into_iter().flatten() {
        if ls
            .check(path, None, false, true, &req.tokens)
            .await
            .is_err()
        {
            return Err(Refusal::Status(StatusCode::LOCKED));
        }
    }
    Ok(())
}

/// The destination's folder and name (write access checked), and the node it replaces (write
/// access checked, or read for `Overwrite: F`, which is then `412`). A missing parent is
/// `409`; the bucket level is `403`.
async fn target(s: &Services, principal: &Principal, req: &CopyMove) -> Result<Target, Refusal> {
    let op = req.kind.operation();
    match locate(s, principal, &req.dest).await? {
        Location::Buckets | Location::NoBucket => Err(AppError::forbidden(
            "WebDAV creates nothing beside the drives; create inside one",
        )
        .into()),
        Location::Missing { parent, missing } if missing.len() == 1 => {
            object_paths::authorize(s, principal, &parent, Access::Write, op).await?;
            let name = missing
                .into_iter()
                .next()
                .ok_or(Refusal::Status(StatusCode::CONFLICT))?;
            Ok(Target {
                parent: parent.id,
                drive: parent.drive,
                name,
                existing: None,
            })
        }
        Location::Missing { .. } => Err(Refusal::Status(StatusCode::CONFLICT)),
        Location::Node(existing) => replaced(s, principal, req, existing).await,
    }
}

async fn replaced(
    s: &Services,
    principal: &Principal,
    req: &CopyMove,
    existing: Node,
) -> Result<Target, Refusal> {
    let op = req.kind.operation();
    if !req.overwrite {
        object_paths::authorize(s, principal, &existing, Access::Read, op).await?;
        return Err(Refusal::Status(StatusCode::PRECONDITION_FAILED));
    }
    object_paths::authorize(s, principal, &existing, Access::Write, op).await?;
    keep_scope_root(principal, &existing)?;
    let parent = existing
        .parent
        .ok_or_else(|| AppError::forbidden("a drive root cannot be replaced"))?;
    Ok(Target {
        parent,
        drive: existing.drive,
        name: existing.name.clone(),
        existing: Some(existing),
    })
}

/// The refusals that need no lookup: onto itself, into its own subtree, over a folder holding
/// it, across drives, and a MOVE of the credential's folder or a drive root.
fn check_paths(
    req: &CopyMove,
    principal: &Principal,
    source: &Node,
    target: &Target,
) -> Result<(), AppError> {
    if req.source == req.dest || within(&req.dest, &req.source) {
        return Err(AppError::forbidden(
            "the destination is the source or inside it",
        ));
    }
    if target.existing.is_some() && within(&req.source, &req.dest) {
        return Err(AppError::forbidden("the destination holds the source"));
    }
    if source.drive != target.drive {
        return Err(AppError::forbidden(
            "WebDAV moves and copies only within a drive",
        ));
    }
    if req.kind == Kind::Move {
        keep_scope_root(principal, source)?;
        if source.parent.is_none() {
            return Err(AppError::forbidden("a drive root cannot be moved"));
        }
    }
    Ok(())
}

/// Whether `inner` is strictly below `outer`. Paths name nodes one to one, so this is the
/// subtree relation.
fn within(inner: &DavPath, outer: &DavPath) -> bool {
    let trim = |p: &DavPath| -> Vec<u8> {
        let bytes = p.as_bytes();
        bytes.strip_suffix(b"/").unwrap_or(bytes).to_vec()
    };
    let (inner, mut outer) = (trim(inner), trim(outer));
    outer.push(b'/');
    inner.starts_with(&outer)
}

/// The access and lock checks the use cases make, run before the destination is trashed:
/// a MOVE needs write on the folder the source leaves, and no one else's lock may cover the
/// source (MOVE), the destination folder or the replaced node.
async fn check_writable(
    s: &Services,
    principal: &Principal,
    kind: Kind,
    source: &Node,
    target: &Target,
) -> Result<(), AppError> {
    let ctx = &principal.ctx;
    if let (Kind::Move, Some(from)) = (kind, source.parent) {
        access::authorize_node(s, ctx, from, Access::Write).await?;
    }
    let mut tx = s.uow.begin().await?;
    let at = s.clock.now();
    if kind == Kind::Move {
        locks::ensure_detachable(tx.as_mut(), ctx, source, at).await?;
    }
    locks::ensure_writable(tx.as_mut(), ctx, target.parent, at).await?;
    if let Some(existing) = &target.existing {
        locks::ensure_detachable(tx.as_mut(), ctx, existing, at).await?;
    }
    tx.rollback().await
}

/// Renames and reparents in one update, so the node keeps its ID, subtree and versions.
async fn move_node(
    s: &Services,
    principal: &Principal,
    source: &Node,
    target: &Target,
) -> Result<(), AppError> {
    let mut cmd = UpdateNode::new(source.id);
    if target.name != source.name {
        cmd.name = Some(target.name.as_str().to_owned());
    }
    if Some(target.parent) != source.parent {
        cmd.parent = Some(target.parent);
    }
    tree::update_node(s, &principal.ctx, cmd, |_| Ok(())).await?;
    Ok(())
}

/// One `copy_node` for a file or a folder with its subtree (keeping the folder's confidential
/// flag). `Depth: 0` copies a folder without its members: a new empty folder, refused for a
/// confidential folder, whose flag a new folder would not carry.
async fn copy(
    s: &Services,
    principal: &Principal,
    source: &Node,
    target: &Target,
    deep: bool,
) -> Result<(), AppError> {
    let parent = target.parent;
    let name = target.name.as_str().to_owned();
    if deep || source.kind != NodeKind::Folder {
        let cmd = CopyNode {
            source: source.id,
            parent: Some(parent),
            name: Some(name),
        };
        tree::copy_node(s, &principal.ctx, cmd).await?;
        return Ok(());
    }
    if source.confidential {
        return Err(AppError::forbidden(
            "copy a confidential folder with Depth: infinity, so the copy stays confidential",
        ));
    }
    tree::create_folder(s, &principal.ctx, CreateFolder { parent, name }).await?;
    Ok(())
}

/// The response for a refused request. The tree's refusals (a cycle, the depth limit, a
/// trashed node, a move across drives) are `403`, an existing name `412`; `503`, `423` and the
/// rest are the endpoint's usual answers.
fn refusal(err: &AppError) -> Response {
    let status = match err.code() {
        ErrorCode::Cycle
        | ErrorCode::DepthLimit
        | ErrorCode::InvalidRequest
        | ErrorCode::Conflict => StatusCode::FORBIDDEN,
        ErrorCode::NameConflict => StatusCode::PRECONDITION_FAILED,
        ErrorCode::ContentDestroyed => StatusCode::NOT_FOUND,
        _ => return error_response(err),
    };
    (status, err.detail().to_owned()).into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn parse(kind: Kind, pairs: &[(&'static str, &str)]) -> Result<CopyMove, StatusCode> {
        CopyMove::parse(kind, "/dav/personal/a%20b.txt", &headers(pairs))
    }

    #[test]
    fn the_destination_may_be_a_path_or_a_url_below_dav() {
        let req = parse(Kind::Move, &[("destination", "/dav/personal/c.txt")]).unwrap();
        assert_eq!(req.dest.as_bytes(), b"/personal/c.txt");
        assert_eq!(req.source.as_bytes(), b"/personal/a b.txt");
        assert!(req.overwrite && req.deep);
        let url = [("destination", "https://drive.example/dav/team-docs/x%20y")];
        let req = parse(Kind::Copy, &url).unwrap();
        assert_eq!(req.dest.as_bytes(), b"/team-docs/x y");
        let outside = [("destination", "https://drive.example/v1/files")];
        assert_eq!(
            parse(Kind::Copy, &outside).unwrap_err(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(parse(Kind::Copy, &[]).unwrap_err(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn depth_zero_is_for_copy_and_overwrite_is_t_or_f() {
        let dest = ("destination", "/dav/personal/c");
        let copy = parse(Kind::Copy, &[dest, ("depth", "0"), ("overwrite", "F")]).unwrap();
        assert!(!copy.deep && !copy.overwrite);
        let refused = [
            parse(Kind::Move, &[dest, ("depth", "0")]),
            parse(Kind::Copy, &[dest, ("depth", "1")]),
            parse(Kind::Copy, &[dest, ("overwrite", "maybe")]),
        ];
        for res in refused {
            assert_eq!(res.unwrap_err(), StatusCode::BAD_REQUEST);
        }
    }

    #[test]
    fn state_tokens_come_from_the_if_lists() {
        let value = "</dav/personal/a> (<opaquelocktoken:1> [\"etag\"]) (Not <urn:uuid:2>)";
        let map = headers(&[("if", value)]);
        assert_eq!(submitted_tokens(&map), ["opaquelocktoken:1", "urn:uuid:2"]);
        assert_eq!(submitted_tokens(&HeaderMap::new()), Vec::<String>::new());
    }

    #[test]
    fn within_is_strictly_below() {
        let path = |p: &str| dav_path(p).unwrap();
        assert!(within(&path("/dav/a/b"), &path("/dav/a")));
        assert!(within(&path("/dav/a/b/"), &path("/dav/a/")));
        assert!(!within(&path("/dav/a"), &path("/dav/a")));
        assert!(!within(&path("/dav/ab"), &path("/dav/a")));
        assert!(within(&path("/dav/a"), &path("/dav/")));
    }
}
