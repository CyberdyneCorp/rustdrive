//! The protocol between hook callers (`rustdrive-hooks-client`, in the api, worker, s3, dav
//! and mcp roles) and the `hooks` role (`rustdrive-hooks-wasmtime`), decision C14 of phase 5.
//!
//! One TCP connection per operation. Frames are length-delimited (`tokio-util`
//! [`LengthDelimitedCodec`](tokio_util::codec::LengthDelimitedCodec), 4-byte big-endian
//! length, at most [`MAX_FRAME`] bytes); each frame holds one JSON message tagged by `type`.
//! Binary payloads travel as standard base64 in pieces of at most [`MAX_CHUNK_BYTES`], so
//! every frame fits.
//!
//! ```text
//! caller                                   hooks role
//!   Hello { token }                    ->
//!                                      <-  Refused { reason }        (bad token: closes)
//!   Validate { size }                  ->
//!   ComponentPart { data } ...         ->
//!                                      <-  Validated { world, version } | Invalid { mismatch }
//!
//!   Run { sha256, trigger, file, limits } ->
//!                                      <-  NeedComponent             (not cached)
//!   Component { size }                 ->
//!   ComponentPart { data } ...         ->
//!                                      <-  ReadChunk { offset, len }
//!   Chunk { data } | ChunkError        ->
//!                                      <-  GetMetadata { namespace }
//!   Metadata { doc } | MetadataError   ->
//!                                      <-  HttpFetch { request }
//!   Fetched { result }                 ->
//!                                      <-  Log { level, message } ...
//!                                      <-  Done { report }
//! ```
//!
//! A connection that drops before `Done` is outcome `crashed` for the caller. The hooks role
//! never writes anything: the writes a run asks for come back in its [`WireReport`].

pub mod chunks;
pub mod codec;
pub mod messages;

pub use chunks::{AssembleError, Assembler, MAX_CHUNK_BYTES, parts};
pub use codec::{
    CallerCodec, CallerFramed, CodecError, JsonCodec, MAX_FRAME, WorkerCodec, WorkerFramed, caller,
    worker,
};
pub use messages::{
    CallerMessage, FetchRequest, FetchResult, WireAnnotation, WireFile, WireLimits, WireLog,
    WireOutcome, WireReport, WireTrigger, WorkerMessage,
};

/// The protocol version a caller announces in `Hello`; the hooks role refuses another.
pub const PROTOCOL_VERSION: u32 = 1;
