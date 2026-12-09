//! `upload_file`: a new text file, through the simple upload of `POST /v1/files` (the same
//! use case, so the same version, `file.created` event and audit row as REST).

use bytes::Bytes;
use rustdrive_application::RequestContext;
use rustdrive_application::metrics::{self, Interface};
use rustdrive_application::usecases::upload::{self as uc, SimpleUpload};
use rustdrive_domain::NodeId;
use serde_json::json;

use super::{NodeSummary, ToolResult, app_error};
use crate::McpState;
use crate::inputs::UploadFileInput;

/// The MIME type of content uploaded without one.
const DEFAULT_MIME_TYPE: &str = "text/plain";

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: UploadFileInput,
) -> ToolResult {
    let target = uc::target_from(
        Some(NodeId::from_uuid(input.parent_id)),
        Some(input.name),
        None,
    )
    .map_err(|e| app_error(&e))?;
    let body = Bytes::from(input.content.into_bytes());
    count_received(&body);
    let cmd = SimpleUpload {
        target,
        mime_type: mime_type(input.mime_type),
        body: Box::pin(futures::stream::once(async move { Ok(body) })),
    };
    let uploaded = uc::simple_upload(&state.services, ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    Ok(json!({
        "file": NodeSummary::of(&uploaded.node),
        "versionId": uploaded.version.id.as_uuid(),
    }))
}

/// Counts the content in `rustdrive_upload_bytes_total{interface="mcp"}`, as REST counts the
/// body bytes it reads.
fn count_received(body: &Bytes) {
    metrics::record_upload(Interface::Mcp, body.len());
}

/// The MIME type asked for, or plain UTF-8 text.
fn mime_type(asked: Option<String>) -> String {
    asked
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| DEFAULT_MIME_TYPE.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_the_default_type() {
        assert_eq!(mime_type(None), DEFAULT_MIME_TYPE);
        assert_eq!(mime_type(Some("  ".into())), DEFAULT_MIME_TYPE);
        assert_eq!(mime_type(Some(" text/markdown ".into())), "text/markdown");
    }

    #[test]
    fn uploads_count_in_the_upload_metric_as_mcp() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        ::metrics::with_local_recorder(&recorder, || {
            count_received(&Bytes::from_static(b"hello"));
        });
        let text = handle.render();
        let line = r#"rustdrive_upload_bytes_total{interface="mcp"} 5"#;
        assert!(text.contains(line), "{text}");
    }
}
