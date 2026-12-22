//! [`HttpModelGateway`]: the `ModelGateway` port over HTTP.

use std::fmt;
use std::time::Instant;

use async_trait::async_trait;
use bytes::Bytes;
use reqwest::Url;
use rustdrive_application::ports::{
    EmbedBatch, Embeddings, GatewayError, ModelAnswer, ModelContent, ModelGateway, ModelOperation,
    ModelPicture, OutputBudget, TokenUsage,
};
use rustdrive_domain::{AnswerProblem, Description, LabelName, Transcript};
use serde_json::Value;

use crate::http::{self, MAX_CHAT_ANSWER_BYTES, MAX_EMBED_ANSWER_BYTES, bad_answer};
use crate::settings::{GatewaySettings, ModelNames, SettingsError, endpoint};
use crate::{chat, embeddings, prompt};

/// The built-in samples of [`ModelGateway::probe`].
const SAMPLE_TEXT: &str = "Rustdrive connection test. This sentence is not from a file.";
/// The words "Rustdrive connection test" in black on white.
const SAMPLE_PICTURE: &[u8] = include_bytes!("sample.jpg");

/// An OpenAI-compatible gateway, reached with one pooled client.
#[derive(Clone)]
pub struct HttpModelGateway {
    client: reqwest::Client,
    chat_url: Url,
    embeddings_url: Url,
    models: ModelNames,
}

/// Not the address, which may name a private host.
impl fmt::Debug for HttpModelGateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpModelGateway")
            .field("models", &self.models)
            .finish_non_exhaustive()
    }
}

impl HttpModelGateway {
    /// Checks the settings; sends nothing. Warns when files would travel over plain HTTP.
    pub fn new(settings: &GatewaySettings) -> Result<Self, SettingsError> {
        let chat_url = endpoint(settings, "chat/completions")?;
        if chat_url.scheme() == "http" {
            tracing::warn!(
                "the model gateway is reached over plain http: files sent to it are not encrypted in transit by Rustdrive"
            );
        }
        Ok(Self {
            client: http::client(settings)?,
            chat_url,
            embeddings_url: endpoint(settings, "embeddings")?,
            models: settings.models.clone(),
        })
    }

    /// Asks a chat model and has `check` judge its words.
    async fn ask<T>(
        &self,
        operation: ModelOperation,
        model: &str,
        body: &Value,
        check: impl FnOnce(&str) -> Result<T, AnswerProblem>,
    ) -> Result<ModelAnswer<T>, GatewayError> {
        let started = Instant::now();
        let answer = self
            .post(&self.chat_url, body, MAX_CHAT_ANSWER_BYTES)
            .await
            .and_then(|body| {
                let (words, usage) = chat::words(&body)?;
                let value = check(&words).map_err(|problem| bad_answer(problem, usage))?;
                Ok((value, usage))
            });
        finished(operation, model, started, answer)
    }

    async fn post(&self, url: &Url, body: &Value, cap: usize) -> Result<Bytes, GatewayError> {
        http::post(&self.client, url, body, cap).await
    }
}

/// Logs how a request ended, in classes and counts, and names its model.
fn finished<T>(
    operation: ModelOperation,
    model: &str,
    started: Instant,
    answer: Result<(T, TokenUsage), GatewayError>,
) -> Result<ModelAnswer<T>, GatewayError> {
    let ms = started.elapsed().as_millis();
    match answer {
        Ok((value, usage)) => {
            tracing::debug!(%operation, ms, input = usage.input, output = usage.output, "the model gateway answered");
            Ok(ModelAnswer {
                value,
                usage,
                model: model.to_owned(),
            })
        }
        Err(err) => {
            tracing::warn!(%operation, ms, class = err.class(), error = %err, "a request to the model gateway failed");
            Err(err)
        }
    }
}

#[async_trait]
impl ModelGateway for HttpModelGateway {
    async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError> {
        let (operation, model) = match content {
            ModelContent::Text(_) => (ModelOperation::DescribeText, &self.models.chat),
            ModelContent::Picture(_) => (ModelOperation::DescribePicture, &self.models.vision),
        };
        let body = prompt::describe(model, content, labels, budget);
        self.ask(operation, model, &body, |words| {
            Description::check(words, labels)
        })
        .await
    }

    async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError> {
        let model = &self.models.ocr;
        let body = prompt::transcribe(model, picture, budget);
        self.ask(ModelOperation::Transcribe, model, &body, Transcript::check)
            .await
    }

    async fn embed(&self, batch: &EmbedBatch) -> Result<ModelAnswer<Embeddings>, GatewayError> {
        let operation = ModelOperation::Embed;
        let Some(model) = &self.models.embeddings else {
            return Err(GatewayError::NotConfigured(operation));
        };
        let started = Instant::now();
        let body = embeddings::request(model, batch);
        let answer = self
            .post(&self.embeddings_url, &body, MAX_EMBED_ANSWER_BYTES)
            .await
            .and_then(|body| embeddings::vectors(&body, batch.texts().len()));
        finished(operation, model, started, answer)
    }

    async fn probe(&self, operation: ModelOperation) -> Result<TokenUsage, GatewayError> {
        let text = || SAMPLE_TEXT.to_owned();
        let picture = || ModelPicture(Bytes::from_static(SAMPLE_PICTURE));
        let budget = OutputBudget::Normal;
        match operation {
            ModelOperation::DescribeText => {
                let content = ModelContent::Text(text());
                self.describe(&content, &[], budget).await.map(|a| a.usage)
            }
            ModelOperation::DescribePicture => {
                let content = ModelContent::Picture(picture());
                self.describe(&content, &[], budget).await.map(|a| a.usage)
            }
            ModelOperation::Transcribe => {
                self.transcribe(&picture(), budget).await.map(|a| a.usage)
            }
            ModelOperation::Embed => {
                let batch =
                    EmbedBatch::new(vec![text()]).ok_or(GatewayError::NotConfigured(operation))?;
                self.embed(&batch).await.map(|a| a.usage)
            }
        }
    }
}
