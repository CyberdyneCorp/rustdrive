//! The model gateway (change `ai-metadata-pipeline`, AI4 and AI7): an OpenAI-compatible service
//! that the operator configured, asked for a description, a transcript or embeddings. The
//! production adapter is `rustdrive-ai-gateway`.
//!
//! **Whatever is passed here leaves Rustdrive.** The types have no place for a file name, a
//! path, or an identifier of a file, user or tenant, and nothing here may be given one inside
//! a text. Callers have checked consent and recorded the transfer first.
//!
//! Answers come back checked ([`Description`], [`Transcript`]): a caller never holds the
//! model's raw words. A [`GatewayError`] holds a class, a status and counts only, so it may be
//! logged and stored; what the gateway wrote in an error may quote the file and is not kept.
//! Everything that holds content prints its size only.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{AnswerProblem, Description, LabelName, Transcript};

/// The most label names offered to the model (AI3).
pub const MAX_OFFERED_LABELS: usize = 200;
/// The most texts of one [`EmbedBatch`] (AI4).
pub const MAX_EMBED_BATCH: usize = 64;
/// The longest wait [`GatewayError::retry_after`] reports, whatever the gateway asked for.
pub const MAX_RETRY_AFTER: Duration = Duration::from_hours(24);

/// A picture for the model: a JPEG made by the thumbnail renderer
/// ([`crate::ports::thumbnail_renderer::MODEL_PICTURE_SIZE`]), never a file as it was uploaded.
#[derive(Clone, PartialEq, Eq)]
pub struct ModelPicture(pub Bytes);

impl fmt::Debug for ModelPicture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ModelPicture({} bytes)", self.0.len())
    }
}

/// The one content of a request.
#[derive(Clone, PartialEq, Eq)]
pub enum ModelContent {
    /// The text of a file, or its beginning.
    Text(String),
    Picture(ModelPicture),
}

impl fmt::Debug for ModelContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
            Self::Picture(picture) => picture.fmt(f),
        }
    }
}

/// How much the model may write. A bad answer is asked for again once, with more room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputBudget {
    #[default]
    Normal,
    Larger,
}

/// 1 to [`MAX_EMBED_BATCH`] texts to embed in one request.
#[derive(Clone, PartialEq, Eq)]
pub struct EmbedBatch(Vec<String>);

impl EmbedBatch {
    /// `None` for no text or too many.
    pub fn new(texts: Vec<String>) -> Option<Self> {
        (1..=MAX_EMBED_BATCH)
            .contains(&texts.len())
            .then_some(Self(texts))
    }

    pub fn texts(&self) -> &[String] {
        &self.0
    }
}

impl fmt::Debug for EmbedBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EmbedBatch({} texts)", self.0.len())
    }
}

/// One vector per text, in the order of the batch, all of the same length and finite. A vector
/// reveals its text (AI9).
#[derive(Clone, PartialEq)]
pub struct Embeddings(pub Vec<Vec<f32>>);

impl fmt::Debug for Embeddings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Embeddings({} vectors)", self.0.len())
    }
}

/// What a request used, as the gateway counts it; zero when it does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
}

/// A checked answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelAnswer<T> {
    pub value: T,
    pub usage: TokenUsage,
    /// The configured name of the model that was asked.
    pub model: String,
}

/// The requests there are, each with a model of its own: also the `operation` label of the
/// metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelOperation {
    DescribeText,
    DescribePicture,
    Transcribe,
    Embed,
}

impl ModelOperation {
    pub const ALL: [Self; 4] = [
        Self::DescribeText,
        Self::DescribePicture,
        Self::Transcribe,
        Self::Embed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DescribeText => "describe_text",
            Self::DescribePicture => "describe_picture",
            Self::Transcribe => "transcribe",
            Self::Embed => "embed",
        }
    }
}

impl fmt::Display for ModelOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why there is no answer. Safe to log and to store: no text, address or key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GatewayError {
    /// No connection, or it broke.
    #[error("the model gateway could not be reached")]
    Unreachable,
    /// No complete answer in time.
    #[error("the model gateway did not answer in time")]
    TimedOut,
    /// The gateway is overloaded or failing (408, 429 or 5xx).
    #[error("the model gateway is not available (status {status})")]
    Unavailable {
        status: u16,
        /// How long it asked to wait, at most [`MAX_RETRY_AFTER`].
        retry_after: Option<Duration>,
    },
    /// The key is wrong or may not use the model (401 or 403): nothing will work until an
    /// operator acts.
    #[error("the model gateway refused the key (status {status})")]
    KeyRefused { status: u16 },
    /// It will not take this request (any other status, redirects included): too long for the
    /// model, or an unknown model.
    #[error("the model gateway refused the request (status {status})")]
    Refused { status: u16 },
    /// It answered, but not with something to use. The tokens were spent all the same.
    #[error("the model's answer cannot be used ({problem})")]
    BadAnswer {
        problem: AnswerProblem,
        usage: TokenUsage,
    },
    /// No model is configured for this operation.
    #[error("no model is configured for {0}")]
    NotConfigured(ModelOperation),
}

impl GatewayError {
    /// The class, for metrics and records.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::TimedOut => "timed_out",
            Self::Unavailable { .. } => "unavailable",
            Self::KeyRefused { .. } => "key_refused",
            Self::Refused { .. } => "refused",
            Self::BadAnswer { .. } => "bad_answer",
            Self::NotConfigured(_) => "not_configured",
        }
    }

    /// The gateway is down, slow or overloaded: the same request may work later (AI15).
    pub fn is_outage(&self) -> bool {
        matches!(
            self,
            Self::Unreachable | Self::TimedOut | Self::Unavailable { .. }
        )
    }

    /// How long the gateway asked to wait.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Unavailable { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

#[async_trait]
pub trait ModelGateway: Send + Sync + fmt::Debug {
    /// A summary of `content`, its language, and labels chosen from `labels`, of which the
    /// first [`MAX_OFFERED_LABELS`] are sent.
    async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError>;

    /// The text in `picture`; empty when it has none.
    async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError>;

    /// One vector per text of `batch`.
    async fn embed(&self, batch: &EmbedBatch) -> Result<ModelAnswer<Embeddings>, GatewayError>;

    /// Asks the model of `operation` about a built-in sample, never a file: whether the
    /// gateway answers, takes the key and serves that model.
    async fn probe(&self, operation: ModelOperation) -> Result<TokenUsage, GatewayError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_to_do_and_quote_nothing() {
        let wait = Some(Duration::from_secs(7));
        let bad = GatewayError::BadAnswer {
            problem: AnswerProblem::CutOff,
            usage: TokenUsage::default(),
        };
        let cases = [
            (GatewayError::Unreachable, "unreachable", true, None),
            (GatewayError::TimedOut, "timed_out", true, None),
            (
                GatewayError::Unavailable {
                    status: 429,
                    retry_after: wait,
                },
                "unavailable",
                true,
                wait,
            ),
            (
                GatewayError::KeyRefused { status: 401 },
                "key_refused",
                false,
                None,
            ),
            (
                GatewayError::Refused { status: 400 },
                "refused",
                false,
                None,
            ),
            (bad, "bad_answer", false, None),
            (
                GatewayError::NotConfigured(ModelOperation::Embed),
                "not_configured",
                false,
                None,
            ),
        ];
        for (err, class, outage, retry_after) in cases {
            assert_eq!(err.class(), class);
            assert_eq!(err.is_outage(), outage, "{class}");
            assert_eq!(err.retry_after(), retry_after, "{class}");
        }
        assert_eq!(
            bad.to_string(),
            "the model's answer cannot be used (cut_off)"
        );
    }

    #[test]
    fn batches_are_bounded() {
        let texts = |n| vec!["a".to_owned(); n];
        assert!(EmbedBatch::new(texts(0)).is_none());
        assert_eq!(EmbedBatch::new(texts(1)).unwrap().texts().len(), 1);
        assert!(EmbedBatch::new(texts(MAX_EMBED_BATCH)).is_some());
        assert!(EmbedBatch::new(texts(MAX_EMBED_BATCH + 1)).is_none());
    }

    #[test]
    fn debug_output_shows_no_content() {
        let content = ModelContent::Text("secret".into());
        let picture = ModelContent::Picture(ModelPicture(Bytes::from_static(b"secret")));
        let batch = EmbedBatch::new(vec!["secret".into()]).unwrap();
        let vectors = Embeddings(vec![vec![0.25]]);
        let shown = format!("{content:?} {picture:?} {batch:?} {vectors:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("0.25"),
            "{shown}"
        );
        assert!(shown.contains("Text(6 bytes)"), "{shown}");
    }
}
