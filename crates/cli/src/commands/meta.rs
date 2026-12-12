//! `meta get|set|patch|rm` (task 3.4): a node's metadata namespace as JSON. `set` and `patch`
//! read the document from the argument, `--file`, or stdin (no argument, or `-`).
//!
//! Without `--json` the commands print the namespace's document; with it, the whole
//! namespace as the API returns it (document, schema version, entity tag, last writer).

use rustdrive_client::types::metadata::MetadataDocument;
use serde::Serialize;
use serde_json::Value;

use crate::args::{MetaArgs, MetaCommand, MetaWriteArgs};
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::pretty::{self, Span, Tone};
use crate::session::Context;

/// What `meta rm` prints.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Deleted {
    path: String,
    namespace: String,
}

pub async fn run(command: MetaCommand, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    match command {
        MetaCommand::Get(args) => get(&args, ctx, io).await,
        MetaCommand::Set(args) => write(args, Mode::Replace, ctx, io).await,
        MetaCommand::Patch(args) => write(args, Mode::MergePatch, ctx, io).await,
        MetaCommand::Rm(args) => remove(&args, ctx, io).await,
    }
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    Replace,
    MergePatch,
}

async fn get(args: &MetaArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut connection = ctx.connect().await?;
    let node = connection.resolve(&args.path).await?;
    let doc = connection
        .client
        .get_metadata(node.id, &args.namespace)
        .await?;
    print_doc(ctx, io, &doc)
}

async fn write(
    args: MetaWriteArgs,
    mode: Mode,
    ctx: Context<'_>,
    io: &mut Io<'_>,
) -> Result<(), Failure> {
    let value = read_document(&args, io)?;
    let mut connection = ctx.connect().await?;
    let target = &args.target;
    let node = connection.resolve(&target.path).await?;
    let client = &connection.client;
    let (id, namespace) = (node.id, target.namespace.as_str());
    let doc = match mode {
        Mode::Replace => client.put_metadata(id, namespace, &value, None).await?,
        Mode::MergePatch => client.patch_metadata(id, namespace, &value, None).await?,
    };
    print_doc(ctx, io, &doc)
}

async fn remove(args: &MetaArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut connection = ctx.connect().await?;
    let node = connection.resolve(&args.path).await?;
    connection
        .client
        .delete_metadata(node.id, &args.namespace, None)
        .await?;
    let done = Deleted {
        path: args.path.to_string(),
        namespace: args.namespace.clone(),
    };
    ctx.output.show(
        io,
        &done,
        |d| format!("removed {} from {}", d.namespace, d.path),
        |d| {
            pretty::line(vec![
                Span::status("removed"),
                Span::plain(" "),
                Span::new(d.namespace.clone(), Tone::Strong),
                Span::plain(format!(" from {}", d.path)),
            ])
        },
    )
}

/// `--json`: the namespace; otherwise its document, pretty-printed (in color on a terminal).
fn print_doc(ctx: Context<'_>, io: &mut Io<'_>, doc: &MetadataDocument) -> Result<(), Failure> {
    ctx.output.show(
        io,
        doc,
        |doc| serde_json::to_string_pretty(&doc.doc).unwrap_or_else(|_| doc.doc.to_string()),
        |doc| pretty::json(&doc.doc),
    )
}

/// The JSON document to write: the argument, the `--file`, or stdin.
fn read_document(args: &MetaWriteArgs, io: &mut Io<'_>) -> Result<Value, Failure> {
    let (text, source) = match (&args.value, &args.file) {
        (Some(value), _) if value != "-" => (value.clone(), "the argument".to_owned()),
        (_, Some(file)) => {
            let text = std::fs::read_to_string(file)
                .map_err(|e| Failure::new(Exit::Failure, format!("{}: {e}", file.display())))?;
            (text, file.display().to_string())
        }
        _ => {
            let mut text = String::new();
            io.input
                .read_to_string(&mut text)
                .map_err(|e| Failure::new(Exit::Failure, format!("stdin: {e}")))?;
            (text, "stdin".to_owned())
        }
    };
    serde_json::from_str(&text)
        .map_err(|e| Failure::new(Exit::Usage, format!("{source} is not valid JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::RemotePath;
    use serde_json::json;

    fn args(value: Option<&str>, file: Option<std::path::PathBuf>) -> MetaWriteArgs {
        MetaWriteArgs {
            target: MetaArgs {
                path: RemotePath::personal_root(),
                namespace: "legal.contract".into(),
            },
            value: value.map(Into::into),
            file,
        }
    }

    fn read(args: &MetaWriteArgs, stdin: &str) -> Result<Value, Failure> {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = stdin.as_bytes();
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive: false,
        };
        read_document(args, &mut io)
    }

    #[test]
    fn the_document_comes_from_the_argument_a_file_or_stdin() {
        let from_arg = read(&args(Some(r#"{"a":1}"#), None), "ignored").unwrap();
        assert_eq!(from_arg, json!({"a": 1}));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.json");
        std::fs::write(&file, r#"{"b":2}"#).unwrap();
        assert_eq!(read(&args(None, Some(file)), "").unwrap(), json!({"b": 2}));
        assert_eq!(
            read(&args(None, None), r#"{"c":3}"#).unwrap(),
            json!({"c": 3})
        );
        assert_eq!(read(&args(Some("-"), None), "[1]").unwrap(), json!([1]));
    }

    #[test]
    fn invalid_json_is_a_usage_error_naming_its_source() {
        let failure = read(&args(None, None), "{not json").unwrap_err();
        assert_eq!(failure.exit, Exit::Usage);
        assert!(
            failure.message.starts_with("stdin is not valid JSON"),
            "{failure}"
        );
        let missing = read(&args(None, Some("/no/such/file.json".into())), "").unwrap_err();
        assert_eq!(missing.exit, Exit::Failure);
    }
}
