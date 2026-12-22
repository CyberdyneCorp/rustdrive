//! The model gateway (change `ai-metadata-pipeline`, AI4 and AI7): the
//! [`ModelGateway`](rustdrive_application::ports::ModelGateway) port over an OpenAI-compatible
//! service, `POST {base}/chat/completions` and `POST {base}/embeddings`.
//!
//! The endpoint is the operator's, so this crate has a client of its own instead of the egress
//! guard: HTTPS unless plain HTTP is allowed explicitly, no proxy, no redirects, a deadline per
//! request and answers read under a cap. A request holds one content, the instructions and
//! label names; no tools, no conversation, no identifier.
//!
//! Nothing here logs or returns a key, an address, a prompt, an answer or the body of an
//! error: failures are a class and a status
//! ([`GatewayError`](rustdrive_application::ports::GatewayError)).
//!
//! Modules:
//! - `settings`: [`GatewaySettings`] and what is refused at startup.
//! - `http`: the client, statuses, deadlines and caps.
//! - `prompt`: what the models are asked, with the answer's JSON Schema.
//! - `chat`, `embeddings`: the two calls' bodies and answers.
//! - `gateway`: [`HttpModelGateway`], the port's implementation.

mod chat;
mod embeddings;
mod gateway;
mod http;
mod prompt;
mod settings;

pub use gateway::HttpModelGateway;
pub use http::{MAX_CHAT_ANSWER_BYTES, MAX_EMBED_ANSWER_BYTES};
pub use settings::{DEFAULT_TIMEOUT, GatewaySettings, ModelNames, SettingsError};
