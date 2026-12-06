//! The `arweave/paths` 0.2.0 path manifest of an Arweave site (decision C19): every file's
//! path mapped to its item, `index.path` the site's index and, with SPA fallback,
//! `fallback.id` the index item, so unknown paths serve it.

use std::collections::BTreeMap;

use rustdrive_application::error::AppError;
use rustdrive_application::ports::{ManifestOptions, Tag};
use rustdrive_domain::{ArweaveId, SitePath};
use serde_json::json;

pub const CONTENT_TYPE: &str = "application/x.arweave-manifest+json";

/// The manifest's tags.
pub fn tags() -> Vec<Tag> {
    vec![Tag::new("Content-Type", CONTENT_TYPE)]
}

/// The manifest document for `files` (path, item ID). The index must be one of the files and
/// paths must be distinct.
pub fn build(
    files: &[(SitePath, ArweaveId)],
    options: &ManifestOptions,
) -> Result<Vec<u8>, AppError> {
    let mut paths = BTreeMap::new();
    for (path, id) in files {
        if path.is_root() {
            return Err(AppError::invalid("a site file has an empty path"));
        }
        if paths
            .insert(path.as_str(), json!({ "id": id.as_str() }))
            .is_some()
        {
            return Err(AppError::invalid("two site files have the same path"));
        }
    }
    let index = options.index.as_str();
    let Some(index_entry) = paths.get(index).cloned() else {
        return Err(AppError::invalid(
            "the site's index is not one of its files",
        ));
    };
    let mut manifest = json!({
        "manifest": "arweave/paths",
        "version": "0.2.0",
        "index": { "path": index },
        "paths": paths,
    });
    if options.fallback {
        manifest["fallback"] = index_entry;
    }
    serde_json::to_vec(&manifest).map_err(AppError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(c: char) -> ArweaveId {
        ArweaveId::parse(c.to_string().repeat(43)).unwrap()
    }

    fn path(p: &str) -> SitePath {
        SitePath::from_request(p).unwrap()
    }

    #[test]
    fn the_manifest_maps_paths_and_falls_back_to_the_index() {
        let files = [
            (path("index.html"), id('a')),
            (path("css/site.css"), id('b')),
        ];
        let options = ManifestOptions {
            index: path("index.html"),
            fallback: true,
        };
        let doc: serde_json::Value =
            serde_json::from_slice(&build(&files, &options).unwrap()).unwrap();
        assert_eq!(doc["manifest"], "arweave/paths");
        assert_eq!(doc["version"], "0.2.0");
        assert_eq!(doc["index"]["path"], "index.html");
        assert_eq!(doc["paths"]["css/site.css"]["id"], id('b').as_str());
        assert_eq!(doc["fallback"]["id"], id('a').as_str());

        let no_fallback = ManifestOptions {
            fallback: false,
            ..options
        };
        let doc: serde_json::Value =
            serde_json::from_slice(&build(&files, &no_fallback).unwrap()).unwrap();
        assert!(doc.get("fallback").is_none());
    }

    #[test]
    fn a_missing_index_or_a_duplicate_path_is_refused() {
        let options = ManifestOptions {
            index: path("index.html"),
            fallback: false,
        };
        assert!(build(&[(path("a.html"), id('a'))], &options).is_err());
        let twice = [(path("index.html"), id('a')), (path("index.html"), id('b'))];
        assert!(build(&twice, &options).is_err());
    }
}
