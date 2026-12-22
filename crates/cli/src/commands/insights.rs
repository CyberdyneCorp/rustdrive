//! `insights`: what a model wrote about a file (`/v1/files/{id}/insights`, change
//! `ai-metadata-pipeline`, AI18). It only reads, unless `--request` asks for them, which sends
//! the file to the organization's provider; then it waits for the answer.
//!
//! It succeeds only when it prints insights. While they are being made it ends with exit 1, and
//! with `--json` also prints the state.
//!
//! **What a model wrote is untrusted**: the plain and the styled output go through
//! [`plain_text`], and say that an AI wrote it.

use std::time::Duration;

use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::insights::{Insights, InsightsPending, InsightsProgress};
use rustdrive_client::{Error, InsightsAnswer, plain_text};
use uuid::Uuid;

use super::when;
use crate::args::InsightsArgs;
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::pretty::{self, Line, Span, Tone};
use crate::session::{Connection, Context};

/// The longest `--request` waits. The request itself stands: a later `insights` reads the answer.
const WAIT_LIMIT: Duration = Duration::from_mins(10);
/// The shortest pause between two reads, whatever `Retry-After` says.
const MIN_PAUSE: Duration = Duration::from_secs(1);
/// The column the values start in.
const KEY_WIDTH: usize = 18;

pub async fn run(args: InsightsArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let mut remote = ctx.connect().await?;
    let file = remote.resolve(&args.path).await?.id;
    let answer = if args.request {
        let asked = remote.client.request_file_insights(file).await;
        let quiet = ctx.output.json;
        wait(&mut remote, file, asked.map_err(refused)?, quiet, io).await?
    } else {
        remote.client.file_insights(file).await.map_err(refused)?
    };
    match answer {
        InsightsAnswer::Ready(insights) => ctx
            .output
            .show(io, &*insights, render, |i| pretty::lines(&report(i))),
        InsightsAnswer::Pending { progress, .. } => {
            if ctx.output.json {
                let state = InsightsPending { state: progress };
                ctx.output.print(io, &state, |_| String::new())?;
            }
            Err(Failure::new(Exit::Failure, not_ready(progress)))
        }
    }
}

/// Reads again after each `Retry-After` until the insights are there or [`WAIT_LIMIT`] would be
/// passed. Says on stderr what it waits for, unless `quiet`.
async fn wait(
    remote: &mut Connection,
    file: Uuid,
    mut answer: InsightsAnswer,
    quiet: bool,
    io: &mut Io<'_>,
) -> Result<InsightsAnswer, Failure> {
    let mut waited = Duration::ZERO;
    let mut told = None;
    while let InsightsAnswer::Pending {
        progress,
        retry_after,
    } = answer
    {
        let pause = retry_after.max(MIN_PAUSE);
        waited = waited.saturating_add(pause);
        if waited > WAIT_LIMIT {
            break;
        }
        if !quiet && told.replace(progress) != Some(progress) {
            // Nothing better to do when stderr itself is gone.
            let _ = writeln!(io.err, "{}", waiting_for(progress));
        }
        tokio::time::sleep(pause).await;
        answer = read_again(remote, file).await?;
    }
    Ok(answer)
}

/// Reads the insights, with a new access token when the old one expired during the wait.
async fn read_again(remote: &mut Connection, file: Uuid) -> Result<InsightsAnswer, Failure> {
    loop {
        match remote.client.file_insights(file).await {
            Err(e) if e.status() == Some(401) => remote.reauthenticate().await?,
            answer => return answer.map_err(refused),
        }
    }
}

fn waiting_for(progress: InsightsProgress) -> &'static str {
    match progress {
        InsightsProgress::Making => {
            "asked for the insights; waiting (Ctrl+C stops the waiting, not the request)"
        }
        InsightsProgress::Waiting => {
            "the AI service does not answer; still waiting (Ctrl+C stops the waiting, not the \
             request)"
        }
    }
}

fn not_ready(progress: InsightsProgress) -> &'static str {
    match progress {
        InsightsProgress::Making => {
            "the insights are still being made; run `rustdrive insights` again later"
        }
        InsightsProgress::Waiting => {
            "the AI service does not answer; the file is sent when it does, which can take hours; \
             run `rustdrive insights` again later"
        }
    }
}

/// A refused request: the exit code of its status, and what a person can do about it.
fn refused(err: Error) -> Failure {
    let retry_after = err.retry_after();
    let mut failure = Failure::from(err);
    let problem = failure.problem.as_deref();
    let message = match problem.map(|p| (p.code, p.reason.as_deref())) {
        Some((ErrorCode::AiOff, _)) => "AI insights are not turned on for your organization".into(),
        Some((ErrorCode::NoInsights, None)) => "the file has no insights; `--request` asks for \
            them, which sends the file to your organization's AI provider"
            .into(),
        Some((ErrorCode::NoInsights, Some(reason))) => {
            format!("no insights could be made: {}", why(reason))
        }
        _ => failure.message,
    };
    let hint = retry_after.map_or_else(String::new, |wait| {
        format!("; try again in {}", about(wait))
    });
    failure.message = plain_text::one_line(&format!("{message}{hint}"));
    failure
}

/// `reason` of `no_insights` in words; one this version does not know as it came.
fn why(reason: &str) -> &str {
    match reason {
        "unsupported" => "files of this type are not supported",
        "damaged" => "the file is damaged",
        "too_large" => "the file is too large",
        "no_text" => "the file has no text",
        "memory" | "crashed" => "the file could not be read",
        "timeout" => "it took too long",
        "bad_answer" => "the AI gave no usable answer",
        "error" => "an error on the server",
        other => other,
    }
}

/// `wait` in one unit, rounded up.
fn about(wait: Duration) -> String {
    let seconds = wait.as_secs();
    match seconds {
        0..=90 => format!("{seconds} s"),
        91..=5400 => format!("{} min", seconds.div_ceil(60)),
        _ => format!("{} h", seconds.div_ceil(3600)),
    }
}

fn render(insights: &Insights) -> String {
    let text = |line: &Line| line.iter().map(|span| span.text.as_str()).collect();
    let lines: Vec<String> = report(insights).iter().map(text).collect();
    lines.join("\n")
}

/// The insights as lines. The text of a picture comes last and indented, so none of its lines
/// reads as a field.
fn report(insights: &Insights) -> Vec<Line> {
    let mut lines = vec![
        vec![Span::new("Written by AI: it can be wrong.", Tone::Warn)],
        field("summary", &insights.summary),
        field("language", &insights.language),
    ];
    if !insights.suggested_labels.is_empty() {
        let names = insights.suggested_labels.iter().map(|l| l.name.as_str());
        lines.push(field(
            "suggested labels",
            &names.collect::<Vec<_>>().join(", "),
        ));
    }
    let made = format!(
        "{} by {} at {}",
        when(Some(insights.made_at)),
        insights.models.join(", "),
        insights.provider
    );
    lines.push(field("made", &made));
    if insights.truncated {
        lines.push(field("note", "only the beginning of the file was read"));
    }
    if insights.outdated {
        lines.push(field("note", "made by an earlier version of Rustdrive"));
    }
    if let Some(text) = &insights.text {
        lines.push(vec![Span::new("text:", Tone::Key)]);
        let text = plain_text::lines(text).replace('\t', "    ");
        lines.extend(text.lines().map(|l| vec![Span::plain(format!("  {l}"))]));
    }
    lines
}

/// `key: value`, the value on one line and safe to print.
fn field(key: &str, value: &str) -> Line {
    let key = format!("{:<KEY_WIDTH$}", format!("{key}:"));
    vec![
        Span::new(key, Tone::Key),
        Span::plain(plain_text::one_line(value)),
    ]
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;

    use super::*;

    fn insights() -> Insights {
        Insights {
            file_id: Uuid::nil(),
            version_id: Uuid::nil(),
            summary: "An invoice from Ann for May.".into(),
            language: "en".into(),
            text: None,
            suggested_labels: Vec::new(),
            truncated: false,
            outdated: false,
            models: vec!["chat-v1".into(), "vision-v1".into()],
            provider: "example".into(),
            made_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn the_report_says_that_an_ai_wrote_it() {
        assert_eq!(
            render(&insights()),
            "Written by AI: it can be wrong.\n\
             summary:          An invoice from Ann for May.\n\
             language:         en\n\
             made:             1970-01-01T00:00:00Z by chat-v1, vision-v1 at example"
        );
    }

    #[test]
    fn notes_and_the_text_follow_and_no_line_of_the_text_reads_as_a_field() {
        let full = Insights {
            text: Some("INVOICE\t12\nsummary: approved".into()),
            truncated: true,
            outdated: true,
            ..insights()
        };
        let text = render(&full);
        let end = "note:             only the beginning of the file was read\n\
                   note:             made by an earlier version of Rustdrive\n\
                   text:\n  INVOICE    12\n  summary: approved";
        assert!(text.ends_with(end), "{text}");
        let styled = pretty::lines(&report(&full)).unwrap();
        assert_eq!(pretty::strip(&styled), text, "styled, the same words");
    }

    #[test]
    fn waits_are_told_in_one_unit() {
        let told = |s| about(Duration::from_secs(s));
        assert_eq!(told(60), "60 s");
        assert_eq!(told(91), "2 min");
        assert_eq!(told(3600), "60 min");
        assert_eq!(told(86_400), "24 h");
    }

    #[test]
    fn a_reason_of_a_later_server_is_shown_as_it_came() {
        assert_eq!(why("no_text"), "the file has no text");
        assert_eq!(why("too_many_pages"), "too_many_pages");
    }
}
