//! The tool catalog (decision C4): every tool's name, the scope it needs, its hints and its
//! input type, in one table. The tool list and the per-call scope check both read it.
//!
//! Read tools need `rustdrive:read` and are read-only; write tools need `rustdrive:write`;
//! sharing tools need `rustdrive:share` and are destructive, because they expose content
//! outside the caller. `move` is not idempotent. No tool reaches outside the drive, so none is
//! open-world.

use std::sync::Arc;

use rmcp::handler::server::common::{schema_for_empty_input, schema_for_input};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use rustdrive_domain::Scope;
use schemars::JsonSchema;

use crate::inputs::{
    AnnotateInput, CreateFileRequestInput, CreateShareLinkInput, GetChangesInput, GetMetadataInput,
    ListFolderInput, MoveInput, ReadFileInput, SearchFilesInput, SetMetadataInput, ShareInput,
    UploadFileInput,
};

/// MCP tool annotations (all hints).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hints {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

const READ: Hints = Hints {
    read_only: true,
    destructive: false,
    idempotent: true,
};
const ADD: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
};
const REPLACE: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
};
const EXPOSE: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: false,
};

/// One tool.
#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// The token scope a call needs.
    pub scope: Scope,
    pub hints: Hints,
    /// The input type's JSON Schema.
    input_schema: fn() -> Arc<JsonObject>,
}

/// The schema of `T`, an object type (a catalog test checks every tool's).
fn schema<T: JsonSchema + 'static>() -> Arc<JsonObject> {
    schema_for_input::<T>().unwrap_or_else(|_| schema_for_empty_input())
}

/// Every tool, read tools first.
pub static CATALOG: [ToolSpec; 12] = [
    ToolSpec {
        name: "search_files",
        title: "Search files",
        description: "Search the files and folders you can read with the filter language \
                      (name, MIME type, labels, metadata, dates). Pages with a cursor.",
        scope: Scope::Read,
        hints: READ,
        input_schema: schema::<SearchFilesInput>,
    },
    ToolSpec {
        name: "list_folder",
        title: "List a folder",
        description: "List one page of a folder's children; omit the folder for your personal \
                      drive's root. Pages with a cursor.",
        scope: Scope::Read,
        hints: READ,
        input_schema: schema::<ListFolderInput>,
    },
    ToolSpec {
        name: "read_file",
        title: "Read a text file",
        description: "Read a text file in bounded chunks; the result gives the next offset. \
                      Binary files are refused with their metadata.",
        scope: Scope::Read,
        hints: READ,
        input_schema: schema::<ReadFileInput>,
    },
    ToolSpec {
        name: "get_metadata",
        title: "Get metadata",
        description: "Get a file's or folder's metadata namespaces.",
        scope: Scope::Read,
        hints: READ,
        input_schema: schema::<GetMetadataInput>,
    },
    ToolSpec {
        name: "get_changes",
        title: "Get changes",
        description: "Get the changes to files you can read after a cursor (polling).",
        scope: Scope::Read,
        hints: READ,
        input_schema: schema::<GetChangesInput>,
    },
    ToolSpec {
        name: "upload_file",
        title: "Upload a text file",
        description: "Create a text file in a folder.",
        scope: Scope::Write,
        hints: ADD,
        input_schema: schema::<UploadFileInput>,
    },
    ToolSpec {
        name: "move",
        title: "Move or rename",
        description: "Move a file or folder to another folder of the same drive, rename it, \
                      or both.",
        scope: Scope::Write,
        hints: ADD,
        input_schema: schema::<MoveInput>,
    },
    ToolSpec {
        name: "set_metadata",
        title: "Set metadata",
        description: "Replace one metadata namespace of a file or folder. Namespaces owned by \
                      hooks, protocols or the system are refused.",
        scope: Scope::Write,
        hints: REPLACE,
        input_schema: schema::<SetMetadataInput>,
    },
    ToolSpec {
        name: "annotate",
        title: "Annotate",
        description: "Add an anchored annotation to a file.",
        scope: Scope::Write,
        hints: ADD,
        input_schema: schema::<AnnotateInput>,
    },
    ToolSpec {
        name: "share",
        title: "Share",
        description: "Give a user, a group or the whole organization a role on a file or \
                      folder.",
        scope: Scope::Share,
        hints: EXPOSE,
        input_schema: schema::<ShareInput>,
    },
    ToolSpec {
        name: "create_share_link",
        title: "Create a share link",
        description: "Create a link that lets anyone holding it open a file or folder.",
        scope: Scope::Share,
        hints: EXPOSE,
        input_schema: schema::<CreateShareLinkInput>,
    },
    ToolSpec {
        name: "create_file_request",
        title: "Create a file request",
        description: "Create an upload-only link that lets anyone holding it add files to a \
                      folder.",
        scope: Scope::Share,
        hints: EXPOSE,
        input_schema: schema::<CreateFileRequestInput>,
    },
];

/// The tool named `name`.
pub fn find(name: &str) -> Option<&'static ToolSpec> {
    CATALOG.iter().find(|spec| spec.name == name)
}

impl ToolSpec {
    pub fn input_schema(&self) -> Arc<JsonObject> {
        (self.input_schema)()
    }

    /// The tool as `tools/list` describes it.
    pub fn tool(&self) -> Tool {
        let annotations = ToolAnnotations::with_title(self.title)
            .read_only(self.hints.read_only)
            .destructive(self.hints.destructive)
            .idempotent(self.hints.idempotent)
            .open_world(false);
        let mut tool = Tool::new(self.name, self.description, self.input_schema());
        tool.title = Some(self.title.to_owned());
        tool.annotations = Some(annotations);
        tool
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(scope: Scope) -> Vec<&'static str> {
        CATALOG
            .iter()
            .filter(|s| s.scope == scope)
            .map(|s| s.name)
            .collect()
    }

    #[test]
    fn scopes_follow_decision_c4() {
        assert_eq!(
            names(Scope::Read),
            [
                "search_files",
                "list_folder",
                "read_file",
                "get_metadata",
                "get_changes"
            ]
        );
        assert_eq!(
            names(Scope::Write),
            ["upload_file", "move", "set_metadata", "annotate"]
        );
        assert_eq!(
            names(Scope::Share),
            ["share", "create_share_link", "create_file_request"]
        );
        assert_eq!(names(Scope::Admin), [] as [&str; 0]);
    }

    #[test]
    fn hints_follow_the_spec() {
        for spec in &CATALOG {
            let read = spec.scope == Scope::Read;
            assert_eq!(spec.hints.read_only, read, "{}", spec.name);
            if spec.scope == Scope::Share {
                assert!(spec.hints.destructive, "{}", spec.name);
            }
        }
        let moving = find("move").map(|s| s.hints.idempotent);
        assert_eq!(moving, Some(false));
    }

    #[test]
    fn every_input_schema_is_an_object_with_properties() {
        // The empty fallback of `schema` has no properties, so this also proves none is used.
        for spec in &CATALOG {
            let object = spec.input_schema();
            assert_eq!(object.get("type"), Some(&"object".into()), "{}", spec.name);
            let properties = object.get("properties").and_then(|p| p.as_object());
            assert!(
                properties.is_some_and(|p| !p.is_empty()),
                "{} has no properties",
                spec.name
            );
        }
    }

    #[test]
    fn names_are_unique_and_found() {
        for spec in &CATALOG {
            assert_eq!(find(spec.name).map(|s| s.name), Some(spec.name));
        }
        assert!(find("pin_to_ipfs").is_none());
    }

    #[test]
    fn the_listed_tool_carries_annotations_and_schema() {
        let tool = find("create_share_link").map(ToolSpec::tool);
        let annotations = tool.as_ref().and_then(|t| t.annotations.clone());
        assert_eq!(annotations.and_then(|a| a.destructive_hint), Some(true));
        let required = tool
            .as_ref()
            .and_then(|t| t.input_schema.get("required").cloned());
        assert_eq!(required, Some(serde_json::json!(["nodeId", "role"])));
    }
}
