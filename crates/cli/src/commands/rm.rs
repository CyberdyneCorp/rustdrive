//! `rm` (task 3.2): move nodes to the trash, or with `--permanent` delete them after a
//! confirmation (`--yes` skips it; without a terminal it is required). Every path is resolved
//! before anything is removed, so a typo in the last one removes nothing.

use std::io::{BufRead, BufReader};

use serde::Serialize;
use uuid::Uuid;

use crate::args::RmArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::paths::RemotePath;
use crate::pretty::{self, Line, Span};
use crate::session::Context;

/// One removed node, as `--json` prints it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Removed {
    path: String,
    id: Uuid,
    permanent: bool,
}

pub async fn run(args: RmArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    if args.paths.iter().any(RemotePath::is_root) {
        return Err(Failure::new(
            Exit::Usage,
            "a drive's root cannot be removed",
        ));
    }
    if args.permanent && !args.yes {
        confirm(io, args.paths.len())?;
    }
    let mut connection = ctx.connect().await?;
    let mut targets = Vec::with_capacity(args.paths.len());
    for path in &args.paths {
        targets.push((path.to_string(), connection.resolve(path).await?.id));
    }
    let mut removed = Vec::with_capacity(targets.len());
    for (path, id) in targets {
        if args.permanent {
            connection.client.delete_file(id).await?;
        } else {
            connection.client.trash_file(id).await?;
        }
        removed.push(Removed {
            path,
            id,
            permanent: args.permanent,
        });
    }
    ctx.output.show(
        io,
        &removed,
        |removed| render(removed),
        |removed| styled(removed),
    )
}

fn render(removed: &[Removed]) -> String {
    let lines: Vec<String> = removed
        .iter()
        .map(|r| format!("{} {}", verb(r), r.path))
        .collect();
    lines.join("\n")
}

/// `trashed` in yellow (it can come back), `deleted` in red.
fn styled(removed: &[Removed]) -> Option<String> {
    let lines: Vec<Line> = removed
        .iter()
        .map(|r| vec![Span::status(verb(r)), Span::plain(format!(" {}", r.path))])
        .collect();
    pretty::lines(&lines)
}

fn verb(removed: &Removed) -> &'static str {
    if removed.permanent {
        "deleted"
    } else {
        "trashed"
    }
}

/// Asks on stderr and reads the answer from stdin; only `y` or `yes` goes on. Without a
/// terminal nobody can answer, so it fails.
fn confirm(io: &mut Io<'_>, count: usize) -> Result<(), Failure> {
    if !io.interactive {
        return Err(Failure::new(
            Exit::Failure,
            "refusing to delete permanently without confirmation; pass --yes",
        ));
    }
    let noun = if count == 1 { "item" } else { "items" };
    write!(
        io.err,
        "Permanently delete {count} {noun}? This cannot be undone. [y/N] "
    )
    .and_then(|()| io.err.flush())
    .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?;
    let mut answer = String::new();
    BufReader::new(&mut *io.input)
        .read_line(&mut answer)
        .map_err(|e| Failure::new(Exit::Failure, e.to_string()))?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(Failure::new(Exit::Failure, "nothing deleted"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confirm_with(input: &str, interactive: bool) -> (Result<(), Failure>, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = input.as_bytes();
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            interactive,
        };
        let result = confirm(&mut io, 2);
        (result, String::from_utf8_lossy(&err).into_owned())
    }

    #[test]
    fn removals_are_colored_by_how_final_they_are() {
        let removed = [
            Removed {
                path: "drive:/a".into(),
                id: Uuid::nil(),
                permanent: false,
            },
            Removed {
                path: "drive:/b".into(),
                id: Uuid::nil(),
                permanent: true,
            },
        ];
        assert_eq!(render(&removed), "trashed drive:/a\ndeleted drive:/b");
        assert_eq!(
            crate::pretty::visible(&styled(&removed).unwrap()),
            "[1;33]trashed[/] drive:/a\n[1;31]deleted[/] drive:/b"
        );
    }

    #[test]
    fn only_yes_confirms() {
        let (result, prompt) = confirm_with("y\n", true);
        assert!(result.is_ok());
        assert!(prompt.contains("Permanently delete 2 items?"), "{prompt}");
        assert!(confirm_with("YES\n", true).0.is_ok());
        for answer in ["n\n", "\n", "", "sure\n"] {
            assert!(confirm_with(answer, true).0.is_err(), "{answer:?}");
        }
    }

    #[test]
    fn without_a_terminal_nothing_is_asked() {
        let (result, prompt) = confirm_with("y\n", false);
        let failure = result.unwrap_err();
        assert!(failure.message.contains("--yes"), "{failure}");
        assert_eq!(prompt, "");
    }
}
