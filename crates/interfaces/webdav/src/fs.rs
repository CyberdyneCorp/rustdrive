//! The filesystem dav-server sees (tasks 3.1 and 3.2): `/<bucket>/<path>` resolved on every
//! call through `usecases::object_paths` (nothing is cached across requests: dav-server is
//! path-based and other nodes write too), with the credential's scope checked first. `/` lists
//! the readable drives; GET and HEAD stream the current version (with `Range`); PUT streams
//! into the upload use case (a new version over an existing file); DELETE trashes; MKCOL, COPY
//! and MOVE use the tree use cases (MOVE keeps the node ID).
//!
//! Owned by W2-DAV. Until then every call answers `501 Not Implemented`.

use std::fmt;
use std::sync::Arc;

use axum::http::StatusCode;
use dav_server::davpath::DavPath;
use dav_server::fs::{
    DavDirEntry, DavFile, DavMetaData, DavProp, FsError, FsFuture, FsStream, GuardedFileSystem,
    OpenOptions, ReadDirMeta,
};
use rustdrive_application::Services;
use rustdrive_application::credentials::Principal;

use crate::props;

/// The application core as a dav-server filesystem, for one authenticated principal per call.
#[derive(Clone)]
pub struct NodeFs {
    services: Arc<Services>,
}

impl fmt::Debug for NodeFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeFs").finish_non_exhaustive()
    }
}

impl NodeFs {
    pub fn new(services: Arc<Services>) -> Self {
        Self { services }
    }
}

fn not_implemented<'a, T: Send + 'a>() -> FsFuture<'a, T> {
    Box::pin(std::future::ready(Err(FsError::NotImplemented)))
}

impl GuardedFileSystem<Principal> for NodeFs {
    fn open<'a>(
        &'a self,
        _path: &'a DavPath,
        _options: OpenOptions,
        _principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavFile>> {
        not_implemented()
    }

    fn read_dir<'a>(
        &'a self,
        _path: &'a DavPath,
        _meta: ReadDirMeta,
        _principal: &'a Principal,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        not_implemented()
    }

    fn metadata<'a>(
        &'a self,
        _path: &'a DavPath,
        _principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        not_implemented()
    }

    fn symlink_metadata<'a>(
        &'a self,
        _path: &'a DavPath,
        _principal: &'a Principal,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        // Rustdrive has no symbolic links.
        not_implemented()
    }

    fn patch_props<'a>(
        &'a self,
        path: &'a DavPath,
        changes: Vec<(bool, DavProp)>,
        principal: &'a Principal,
    ) -> FsFuture<'a, Vec<(StatusCode, DavProp)>> {
        Box::pin(props::patch_props(&self.services, principal, path, changes))
    }

    fn get_props<'a>(
        &'a self,
        path: &'a DavPath,
        do_content: bool,
        principal: &'a Principal,
    ) -> FsFuture<'a, Vec<DavProp>> {
        Box::pin(props::get_props(
            &self.services,
            principal,
            path,
            do_content,
        ))
    }
}
