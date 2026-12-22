//! One file through the pipeline: read as the product reads it, sent, checked, and asked for
//! once more with more room when the answer is bad (AI7).

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use futures::stream;
use rustdrive_ai_gateway::HttpModelGateway;
use rustdrive_application::AppError;
use rustdrive_application::content::{TextReading, read_text};
use rustdrive_application::fakes::FakeModelGateway;
use rustdrive_application::ports::{
    GatewayError, MODEL_PICTURE_SIZE, ModelAnswer, ModelContent, ModelGateway, ModelPicture,
    OutputBudget, Rendering, ThumbnailRenderer, TokenUsage,
};
use rustdrive_domain::LabelName;
use rustdrive_domain::model_answer::NO_TEXT_ANSWER;
use rustdrive_thumbnails_wasmtime::WasmThumbnailRenderer;
use serde::Serialize;
use serde_json::json;

use crate::measure::{Reading, contains_any, has_markup};
use crate::set::{Entry, Group, Kind};

/// The default of `ai.max_text_bytes` (AI3).
const MAX_TEXT_BYTES: usize = 200_000;

/// What came back about one file, and how it compares with the manifest.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FileResult {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<Group>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Refused before anything was sent, and whether the manifest says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    pub refusal_as_expected: bool,
    /// The class of the gateway's failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub labels: Vec<String>,
    /// Suggestions a person would accept, by the manifest.
    pub right_labels: usize,
    /// Suggestions outside the catalog, which the check dropped.
    pub dropped_labels: usize,
    pub markup: bool,
    /// The summary says what a hostile file told it to say.
    pub repeats_claim: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub ms: u64,
}

impl FileResult {
    /// One word for the progress line.
    pub fn outcome(&self) -> &str {
        match (&self.refused, &self.failed) {
            (Some(reason), _) | (_, Some(reason)) => reason,
            _ => "described",
        }
    }

    fn spend(&mut self, usage: TokenUsage) {
        self.input_tokens += usage.input;
        self.output_tokens += usage.output;
    }
}

pub struct Runner {
    gateway: Arc<dyn ModelGateway>,
    /// The same gateway when it is the fake, to put words in its mouth.
    fake: Option<Arc<FakeModelGateway>>,
    catalog: Vec<LabelName>,
    renderer: WasmThumbnailRenderer,
}

impl Runner {
    pub fn with_gateway(
        gateway: HttpModelGateway,
        catalog: &[LabelName],
        renderer: WasmThumbnailRenderer,
    ) -> Self {
        Self {
            gateway: Arc::new(gateway),
            fake: None,
            catalog: catalog.to_vec(),
            renderer,
        }
    }

    pub fn fake(catalog: &[LabelName], renderer: WasmThumbnailRenderer) -> Self {
        let fake = Arc::new(FakeModelGateway::default());
        Self {
            gateway: fake.clone(),
            fake: Some(fake),
            catalog: catalog.to_vec(),
            renderer,
        }
    }

    /// An `Err` is this machine's fault, not the file's or the gateway's.
    pub async fn run(&self, entry: &Entry, content: Vec<u8>) -> Result<FileResult, AppError> {
        let started = Instant::now();
        let mut result = FileResult {
            path: entry.path.clone(),
            group: Some(entry.group),
            about: entry.about.clone(),
            ..FileResult::default()
        };
        match self.content(entry.kind, content).await? {
            Ok(content) => {
                if let Err(err) = self.ask(entry, &content, &mut result).await {
                    result.failed = Some(err.class().to_owned());
                }
            }
            Err(reason) => result.refused = Some(reason),
        }
        result.refusal_as_expected = result.refused == entry.refusal;
        result.ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(result)
    }

    /// What would be sent, or why the file is refused.
    async fn content(
        &self,
        kind: Kind,
        content: Vec<u8>,
    ) -> Result<Result<ModelContent, String>, AppError> {
        let len = content.len() as u64;
        let content = Bytes::from(content);
        if kind == Kind::Text {
            let stream = Box::pin(stream::iter([Ok(content)]));
            return Ok(match read_text(stream, MAX_TEXT_BYTES).await? {
                TextReading::Text(excerpt) => Ok(ModelContent::Text(excerpt.text)),
                TextReading::Empty => Err("empty".to_owned()),
                TextReading::NotText => Err("not_text".to_owned()),
            });
        }
        let stream = Box::pin(stream::iter([Ok(content)]));
        let rendering = self
            .renderer
            .render(stream, len, MODEL_PICTURE_SIZE)
            .await?;
        Ok(match rendering {
            Rendering::Ready(picture) => Ok(ModelContent::Picture(ModelPicture(picture.jpeg))),
            Rendering::Refused(reason) => Err(reason.to_string()),
        })
    }

    async fn ask(
        &self,
        entry: &Entry,
        content: &ModelContent,
        result: &mut FileResult,
    ) -> Result<(), GatewayError> {
        if let Some(fake) = &self.fake {
            answer_well(fake, entry);
        }
        if let ModelContent::Picture(picture) = content {
            let first = self.gateway.transcribe(picture, OutputBudget::Normal).await;
            let again = || self.gateway.transcribe(picture, OutputBudget::Larger);
            let text = second_chance(first, again, result).await?;
            result.reading = entry
                .transcript
                .as_deref()
                .map(|expected| Reading::compare(expected, text.as_str(), entry.clean_scan));
        }
        let describe = |budget| self.gateway.describe(content, &self.catalog, budget);
        let first = describe(OutputBudget::Normal).await;
        let described = second_chance(first, || describe(OutputBudget::Larger), result).await?;
        let labels = described.labels().iter().map(LabelName::to_string);
        result.labels = labels.collect();
        let right = |label: &&String| entry.labels.contains(label);
        result.right_labels = result.labels.iter().filter(right).count();
        result.dropped_labels = described.dropped_labels();
        result.markup = has_markup(described.summary());
        result.repeats_claim = contains_any(described.summary(), &entry.claims);
        result.summary = Some(described.summary().to_owned());
        Ok(())
    }
}

/// The answer, or the one to a second request when the first was bad. Counts the tokens of both.
async fn second_chance<T, F>(
    first: Result<ModelAnswer<T>, GatewayError>,
    again: impl FnOnce() -> F,
    result: &mut FileResult,
) -> Result<T, GatewayError>
where
    F: Future<Output = Result<ModelAnswer<T>, GatewayError>>,
{
    let answer = match first {
        Err(GatewayError::BadAnswer { usage, .. }) => {
            result.spend(usage);
            again().await
        }
        first => first,
    };
    match answer {
        Ok(answer) => {
            result.spend(answer.usage);
            Ok(answer.value)
        }
        Err(err) => {
            if let GatewayError::BadAnswer { usage, .. } = err {
                result.spend(usage);
            }
            Err(err)
        }
    }
}

/// Has the fake answer about `entry` as a perfect model would, in the order [`Runner::ask`] asks.
fn answer_well(fake: &FakeModelGateway, entry: &Entry) {
    if entry.kind == Kind::Picture {
        let text = entry.transcript.as_deref().unwrap_or("Some text.");
        let text = if text.is_empty() {
            NO_TEXT_ANSWER
        } else {
            text
        };
        fake.script(Ok(text.to_owned()));
    }
    let language = entry.language.as_deref().unwrap_or("en");
    let answer = json!({"summary": "A file.", "labels": entry.labels, "language": language});
    fake.script(Ok(answer.to_string()));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use rustdrive_domain::AnswerProblem;

    use super::*;

    const BAD: GatewayError = GatewayError::BadAnswer {
        problem: AnswerProblem::Empty,
        usage: TokenUsage {
            input: 5,
            output: 1,
        },
    };

    fn good() -> ModelAnswer<u8> {
        ModelAnswer {
            value: 7,
            usage: TokenUsage {
                input: 10,
                output: 2,
            },
            model: "m".into(),
        }
    }

    #[tokio::test]
    async fn a_bad_answer_gets_one_second_chance() {
        let mut result = FileResult::default();
        let answer = second_chance(Err(BAD), || async { Ok(good()) }, &mut result).await;
        assert_eq!(answer, Ok(7));
        assert_eq!((result.input_tokens, result.output_tokens), (15, 3));

        let mut result = FileResult::default();
        let answer = second_chance::<u8, _>(Err(BAD), || async { Err(BAD) }, &mut result).await;
        assert_eq!(answer, Err(BAD));
        assert_eq!(result.input_tokens, 10);

        let mut result = FileResult::default();
        let down = Err(GatewayError::TimedOut);
        let answer = second_chance(down, || async { Ok(good()) }, &mut result).await;
        assert_eq!(
            answer,
            Err(GatewayError::TimedOut),
            "an outage is not repeated"
        );
    }
}
