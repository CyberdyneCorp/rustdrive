//! A `ModelGateway` without a model: it records every request, answers with the scripted raw
//! answers or errors first, and otherwise with a fixed answer. Answers pass the same checks as
//! a real gateway's.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::{AnswerProblem, Description, LabelName, Transcript};
use serde_json::json;

use crate::ports::model_gateway::{
    EmbedBatch, Embeddings, GatewayError, MAX_OFFERED_LABELS, ModelAnswer, ModelContent,
    ModelGateway, ModelOperation, ModelPicture, OutputBudget, TokenUsage,
};

/// What every request of the fake uses.
pub const FAKE_USAGE: TokenUsage = TokenUsage {
    input: 100,
    output: 10,
};

/// What a request sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayRequest {
    Describe {
        content: ModelContent,
        labels: Vec<LabelName>,
        budget: OutputBudget,
    },
    Transcribe {
        picture: ModelPicture,
        budget: OutputBudget,
    },
    Embed(EmbedBatch),
    Probe(ModelOperation),
}

#[derive(Debug, Default)]
pub struct FakeModelGateway {
    requests: Mutex<Vec<GatewayRequest>>,
    /// Raw answers of the model, or errors, first in first out.
    scripted: Mutex<VecDeque<Result<String, GatewayError>>>,
}

impl FakeModelGateway {
    /// The next request is answered with `answer`, the model's raw words, or fails. An embed
    /// or a probe takes only the error of one.
    pub fn script(&self, answer: Result<String, GatewayError>) {
        lock(&self.scripted).push_back(answer);
    }

    /// Drops the scripted answers not given yet: the gateway works again.
    pub fn forget_script(&self) {
        lock(&self.scripted).clear();
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<GatewayRequest> {
        lock(&self.requests).clone()
    }

    /// Records `request` and takes the next scripted answer, else `default`.
    fn answer(&self, request: GatewayRequest, default: String) -> Result<String, GatewayError> {
        lock(&self.requests).push(request);
        lock(&self.scripted).pop_front().unwrap_or(Ok(default))
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn checked<T>(value: Result<T, AnswerProblem>) -> Result<ModelAnswer<T>, GatewayError> {
    let usage = FAKE_USAGE;
    let value = value.map_err(|problem| GatewayError::BadAnswer { problem, usage })?;
    Ok(ModelAnswer {
        value,
        usage,
        model: "fake".to_owned(),
    })
}

/// A small vector that depends on the text only.
fn vector(text: &str) -> Vec<f32> {
    let mut sums = [1u16; 4];
    for (i, byte) in text.bytes().enumerate() {
        sums[i % 4] = sums[i % 4].wrapping_add(u16::from(byte));
    }
    sums.map(f32::from).to_vec()
}

#[async_trait]
impl ModelGateway for FakeModelGateway {
    async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError> {
        let labels = &labels[..labels.len().min(MAX_OFFERED_LABELS)];
        let first = labels.first().map(LabelName::as_str);
        let default =
            json!({"summary": "A file.", "labels": Vec::from_iter(first), "language": "en"});
        let request = GatewayRequest::Describe {
            content: content.clone(),
            labels: labels.to_vec(),
            budget,
        };
        let raw = self.answer(request, default.to_string())?;
        checked(Description::check(&raw, labels))
    }

    async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError> {
        let picture = picture.clone();
        let request = GatewayRequest::Transcribe { picture, budget };
        let raw = self.answer(request, "Text in the picture.".to_owned())?;
        checked(Transcript::check(&raw))
    }

    async fn embed(&self, batch: &EmbedBatch) -> Result<ModelAnswer<Embeddings>, GatewayError> {
        self.answer(GatewayRequest::Embed(batch.clone()), String::new())?;
        checked(Ok(Embeddings(
            batch.texts().iter().map(|text| vector(text)).collect(),
        )))
    }

    async fn probe(&self, operation: ModelOperation) -> Result<TokenUsage, GatewayError> {
        self.answer(GatewayRequest::Probe(operation), String::new())?;
        Ok(FAKE_USAGE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> ModelContent {
        ModelContent::Text("Invoice 12".into())
    }

    fn labels() -> Vec<LabelName> {
        vec![LabelName::parse("finance").unwrap()]
    }

    #[tokio::test]
    async fn the_default_answers_are_usable_and_requests_are_recorded() {
        let fake = FakeModelGateway::default();
        let budget = OutputBudget::Normal;
        let described = fake.describe(&text(), &labels(), budget).await.unwrap();
        assert_eq!(described.value.labels(), labels());
        assert_eq!(described.usage, FAKE_USAGE);
        let picture = ModelPicture(bytes::Bytes::from_static(b"jpeg"));
        let read = fake.transcribe(&picture, budget).await.unwrap();
        assert_ne!(read.value.as_str(), "");
        let batch = EmbedBatch::new(vec!["a".into(), "b".into(), "a".into()]).unwrap();
        let Embeddings(vectors) = fake.embed(&batch).await.unwrap().value;
        assert_eq!(vectors.len(), 3);
        assert_eq!(vectors[0], vectors[2]);
        assert_ne!(vectors[0], vectors[1]);
        fake.probe(ModelOperation::Embed).await.unwrap();
        assert_eq!(
            fake.requests(),
            [
                GatewayRequest::Describe {
                    content: text(),
                    labels: labels(),
                    budget
                },
                GatewayRequest::Transcribe { picture, budget },
                GatewayRequest::Embed(batch),
                GatewayRequest::Probe(ModelOperation::Embed),
            ]
        );
    }

    #[tokio::test]
    async fn scripted_answers_are_checked_like_real_ones() {
        let fake = FakeModelGateway::default();
        fake.script(Ok(String::new()));
        fake.script(Err(GatewayError::TimedOut));
        let budget = OutputBudget::Larger;
        let empty = fake.describe(&text(), &labels(), budget).await;
        assert_eq!(
            empty.unwrap_err(),
            GatewayError::BadAnswer {
                problem: AnswerProblem::Empty,
                usage: FAKE_USAGE
            }
        );
        let late = fake.describe(&text(), &labels(), budget).await;
        assert_eq!(late.unwrap_err(), GatewayError::TimedOut);
        assert!(fake.describe(&text(), &labels(), budget).await.is_ok());
    }
}
