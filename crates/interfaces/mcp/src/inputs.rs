//! The tools' input types (decision C4). The catalog derives each tool's input schema from its
//! type, so the schema an agent sees and the arguments a tool parses cannot drift apart. Field
//! names are camelCase, like the REST API's. Doc comments become the schema's descriptions.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

/// `search_files`: the phase-3 search (C8).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchFilesInput {
    /// A query in the filter language, e.g. `name ~ "report" AND mime = "application/pdf"`.
    pub query: String,
    /// Results per page, 1 to 50 (default 50).
    #[serde(default)]
    pub page_size: Option<u16>,
    /// The `nextCursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `list_folder`: one page of a folder's readable children.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListFolderInput {
    /// The folder; omit it for the root of your personal drive.
    #[serde(default)]
    pub folder_id: Option<Uuid>,
    /// Children per page, 1 to 1000 (default 100).
    #[serde(default)]
    pub page_size: Option<u16>,
    /// The `nextCursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `read_file`: a text file's content, one bounded chunk per call (C7).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadFileInput {
    pub file_id: Uuid,
    /// Byte offset to start at: 0, or the `nextOffset` of the previous chunk.
    #[serde(default)]
    pub offset: Option<u64>,
    /// Most bytes wanted; the server caps it. Needed for files above the server's size limit.
    #[serde(default)]
    pub length: Option<u64>,
}

/// `get_metadata`: a node's metadata namespaces.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetMetadataInput {
    pub node_id: Uuid,
    /// One namespace, such as `legal.contract`; omit it for every namespace.
    #[serde(default)]
    pub namespace: Option<String>,
}

/// `get_changes`: changes after a cursor (polling; live watch arrives in phase 5).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetChangesInput {
    /// The `nextCursor` of the previous call; omit it to start at the feed's end.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Only this drive's changes.
    #[serde(default)]
    pub drive_id: Option<Uuid>,
    /// Changes per page, 1 to 1000 (default 100).
    #[serde(default)]
    pub page_size: Option<u16>,
}

/// `upload_file`: a new text file.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadFileInput {
    /// The folder to create the file in.
    pub parent_id: Uuid,
    pub name: String,
    /// The file's text content.
    pub content: String,
    /// The MIME type; `text/plain` by default.
    #[serde(default)]
    pub mime_type: Option<String>,
}

/// `move`: a new parent folder, a new name, or both.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MoveInput {
    pub node_id: Uuid,
    /// The new parent folder, in the same drive.
    #[serde(default)]
    pub new_parent_id: Option<Uuid>,
    #[serde(default)]
    pub new_name: Option<String>,
}

/// `set_metadata`: replace one metadata namespace of a node. `hook.*`, `system.*`, `s3.*` and
/// `dav.*` are refused.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetMetadataInput {
    pub node_id: Uuid,
    /// The namespace, such as `legal.contract`.
    pub namespace: String,
    /// The namespace's new document: a JSON object.
    pub document: Map<String, Value>,
}

/// `annotate`: an anchored annotation on a file.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotateInput {
    pub file_id: Uuid,
    /// Where the annotation points, as in the REST API: `{"type": "text_range", "start",
    /// "end"}`, `{"type": "bbox", "page", "x", "y", "w", "h"}` or `{"type": "time_range",
    /// "start_ms", "end_ms"}`.
    pub anchor: Value,
    /// The annotation's content: a JSON object.
    pub body: Map<String, Value>,
}

/// Who a `share` grant is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectKind {
    User,
    Group,
    /// The whole organization.
    Org,
}

/// The role a `share` grant gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShareRole {
    Viewer,
    Commenter,
    Editor,
}

/// `share`: give a user, a group or the organization a role on a node.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareInput {
    pub node_id: Uuid,
    pub subject_type: SubjectKind,
    /// A user's subject, a group's ID, or the organization's ID.
    pub subject_id: String,
    pub role: ShareRole,
}

/// The role a share link gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkRole {
    View,
    Comment,
    Edit,
}

/// `create_share_link`: a link anyone holding it can open.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateShareLinkInput {
    pub node_id: Uuid,
    pub role: LinkRole,
    /// Days until the link expires; the server's maximum by default.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
    /// A password the link asks for.
    #[serde(default)]
    pub password: Option<String>,
    /// Most downloads allowed through the link.
    #[serde(default)]
    pub max_downloads: Option<u32>,
}

/// `create_file_request`: an upload-only link into a folder.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateFileRequestInput {
    pub folder_id: Uuid,
    pub title: String,
    /// What uploaders are asked for.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Days until the request closes.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}
