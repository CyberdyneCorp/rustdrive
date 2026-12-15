//! The filesystem dav-server sees (tasks 3.1 and 3.2).
//!
//! `/dav/<bucket>/<path>` is resolved on every call through `usecases::object_paths` ([`locate`]),
//! with the credential's scope checked first; nothing is cached across requests, since
//! dav-server is path-based and other nodes write too. A folder-scoped credential sees its
//! folder as `/dav/` itself.
//!
//! - `/` lists the readable drives ([`tree::read_dir`]); a folder lists its live children.
//! - GET and HEAD stream the current version, with `Range` ([`read`]).
//! - PUT goes through the upload use cases ([`write`], decision C8): a new version over an
//!   existing file, keeping its ID. A PUT or COPY past the storage quota is `507` with the
//!   reason as plain text; PROPFIND answers the RFC 4331 quota properties of collections.
//! - DELETE trashes, MKCOL creates a folder ([`tree`]). A DELETE of the backup an app's safe
//!   save left behind merges the saved file into it instead, so the file keeps its ID
//!   (`usecases::tree::merge_safe_save`, within `dav.safe_save_window_seconds`).
//! - MOVE renames or reparents (keeping the node ID) and COPY copies a file or a folder with
//!   its subtree, sharing blobs; both are answered before dav-server runs ([`copymove`]), so a
//!   refused request never trashes the destination it would have replaced.
//!
//! Each operation authorizes the node it acts on through `object_paths::authorize` (404 for
//! what the caller cannot read or the credential cannot reach, 403 for a write it may not make,
//! `authz.denied` recorded), then runs the use case as the credential's user. Failures that
//! dav-server cannot express (`503`, `423`) go through the request's [`Exchange`].

mod copymove;
mod exchange;
mod locate;
mod meta;
mod read;
mod tree;
mod write;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode};
use dav_server::davpath::DavPath;
use dav_server::fs::{
    DavDirEntry, DavFile, DavMetaData, DavProp, FsFuture, FsStream, GuardedFileSystem, OpenOptions,
    ReadDirMeta,
};
use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::upload;
use rustdrive_application::{AppError, Services};

pub use copymove::{CopyMove, copy_or_move};
pub use exchange::Exchange;
pub(crate) use locate::node_at;

use crate::props;

const DEPTH: &str = "depth";

/// The application core as a dav-server filesystem; one per request.
#[derive(Clone)]
pub struct NodeFs {
    services: Arc<Services>,
    exchange: Exchange,
    /// `dav.safe_save_window_seconds`.
    safe_save_window: Duration,
}

impl fmt::Debug for NodeFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeFs").finish_non_exhaustive()
    }
}

impl NodeFs {
    pub fn new(services: Arc<Services>, exchange: Exchange, safe_save_window: Duration) -> Self {
        Self {
            services,
            exchange,
            safe_save_window,
        }
    }

    /// Runs `op`, turning its error into dav-server's (recorded in the exchange).
    fn run<'a, T: Send + 'a>(
        &'a self,
        op: impl Future<Output = Result<T, AppError>> + Send + 'a,
    ) -> FsFuture<'a, T> {
        Box::pin(async move { op.await.map_err(|err| self.exchange.fail(&err)) })
    }
}

/// Rewrites what dav-server would get wrong for Rustdrive before it sees the request.
///
/// DELETE of a folder: dav-server deletes a folder's members one by one before the folder
/// unless `Depth: 0`; trashing them one by one would make each its own trash entry, which a
/// restore of the folder would not bring back. Rustdrive trashes a folder with its subtree in
/// one step, so DELETE always runs as `Depth: 0`, which RFC 4918 section 9.6.1 makes mean the
/// same. Only a missing or `infinity` Depth is rewritten; any other value reaches dav-server,
/// which answers `400`.
pub fn prepare(req: &mut Request) {
    if req.method() != Method::DELETE {
        return;
    }
    let depth = req.headers().get(DEPTH).map(HeaderValue::as_bytes);
    if depth.is_none_or(|d| d.trim_ascii().eq_ignore_ascii_case(b"infinity")) {
        req.headers_mut()
            .insert(DEPTH, HeaderValue::from_static("0"));
    }
}

impl GuardedFileSystem<Principal> for NodeFs {
    fn open<'a>(
        &'a self,
        path: &'a DavPath,
        options: OpenOptions,
        principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavFile>> {
        let services = self.services.clone();
        let exchange = self.exchange.clone();
        self.run(async move {
            if options.write {
                write::open(services, exchange, principal, path, &options).await
            } else {
                read::open(services, exchange, principal, path).await
            }
        })
    }

    fn read_dir<'a>(
        &'a self,
        path: &'a DavPath,
        _meta: ReadDirMeta,
        principal: &'a Principal,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        self.run(tree::read_dir(&self.services, principal, path))
    }

    fn metadata<'a>(
        &'a self,
        path: &'a DavPath,
        principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.run(meta::of_path(&self.services, principal, path))
    }

    fn symlink_metadata<'a>(
        &'a self,
        path: &'a DavPath,
        principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        // Rustdrive has no symbolic links.
        self.metadata(path, principal)
    }

    fn create_dir<'a>(&'a self, path: &'a DavPath, principal: &'a Principal) -> FsFuture<'a, ()> {
        self.run(tree::create_dir(&self.services, principal, path))
    }

    fn remove_dir<'a>(&'a self, path: &'a DavPath, principal: &'a Principal) -> FsFuture<'a, ()> {
        self.run(tree::remove(
            &self.services,
            principal,
            path,
            Duration::ZERO,
        ))
    }

    fn remove_file<'a>(&'a self, path: &'a DavPath, principal: &'a Principal) -> FsFuture<'a, ()> {
        let window = self.safe_save_window;
        self.run(tree::remove(&self.services, principal, path, window))
    }

    /// RFC 4331 `DAV:quota-used-bytes` and `DAV:quota-available-bytes` of collections: the
    /// caller's tighter scope (their cap when it leaves less room than the tenant's limit),
    /// and no available bytes without any limit (quotas Q19).
    fn get_quota<'a>(&'a self, principal: &'a Principal) -> FsFuture<'a, (u64, Option<u64>)> {
        self.run(async move {
            let room = upload::room(&self.services, &principal.ctx).await?;
            Ok((room.used, room.limit))
        })
    }

    fn have_props<'a>(
        &'a self,
        path: &'a DavPath,
        principal: &'a Principal,
    ) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(std::future::ready(props::have_props(principal, path)))
    }

    fn patch_props<'a>(
        &'a self,
        path: &'a DavPath,
        changes: Vec<(bool, DavProp)>,
        principal: &'a Principal,
    ) -> FsFuture<'a, Vec<(StatusCode, DavProp)>> {
        self.run(props::patch_props(&self.services, principal, path, changes))
    }

    fn get_props<'a>(
        &'a self,
        path: &'a DavPath,
        do_content: bool,
        principal: &'a Principal,
    ) -> FsFuture<'a, Vec<DavProp>> {
        self.run(props::get_props(
            &self.services,
            principal,
            path,
            do_content,
        ))
    }

    fn get_prop<'a>(
        &'a self,
        path: &'a DavPath,
        prop: DavProp,
        principal: &'a Principal,
    ) -> FsFuture<'a, Vec<u8>> {
        self.run(props::get_prop(&self.services, principal, path, prop))
    }
}
