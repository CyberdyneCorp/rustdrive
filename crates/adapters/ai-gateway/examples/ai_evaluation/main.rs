//! Runs the evaluation set of `evaluation/ai` through a model gateway and measures the answers
//! (AI pipeline AI19): the same reading, prompts and checks as the product.
//!
//! ```text
//! # What CI runs: a fake model, nothing leaves the machine.
//! RUSTDRIVE_THUMBNAIL_MODULE=/abs/path/rustdrive_thumbnailer.wasm \
//!   cargo run -p rustdrive-ai-gateway --example ai_evaluation -- --fake
//! # A real gateway, started by a person (evaluation/ai/README.md).
//! ... --example ai_evaluation -- --base-url https://... --api-key-file key \
//!   --chat-model a --vision-model b --ocr-model c --out docs/ops/reference-runs/ai-...
//! ```
//!
//! It reads the files that the set's manifest lists, with the SHA-256 written there, and no
//! other: there is no option for another directory, so a customer's file cannot be sent.

#![allow(clippy::print_stdout, reason = "a command-line measurement")]

mod measure;
mod report;
mod run;
mod set;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use rustdrive_ai_gateway::{DEFAULT_TIMEOUT, GatewaySettings, HttpModelGateway, ModelNames};
use rustdrive_thumbnails_wasmtime::{ThumbnailLimits, WasmThumbnailRenderer};

use crate::report::Report;
use crate::run::Runner;
use crate::set::EvaluationSet;

#[derive(Parser)]
#[command(about = "Runs the evaluation set in evaluation/ai through a model gateway")]
struct Options {
    /// Answer with a fake model instead of a gateway.
    #[arg(long, conflicts_with_all = ["base_url", "api_key_file"])]
    fake: bool,
    /// The gateway's address, usually ending in /v1. It is not written to the report.
    #[arg(long, env = "RUSTDRIVE_AI_EVALUATION_URL", hide_env_values = true)]
    base_url: Option<String>,
    /// A file holding the gateway's key.
    #[arg(long)]
    api_key_file: Option<PathBuf>,
    /// Allow an http:// address.
    #[arg(long)]
    allow_http: bool,
    #[arg(long, default_value = "chat")]
    chat_model: String,
    #[arg(long, default_value = "vision")]
    vision_model: String,
    #[arg(long, default_value = "ocr")]
    ocr_model: String,
    /// Write report.json and summaries.md to this directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Only these files, by their path in the manifest (texts/en-01-invoice.txt).
    files: Vec<String>,
}

fn gateway(options: &Options) -> Result<HttpModelGateway, Box<dyn Error>> {
    let (Some(base_url), Some(key)) = (&options.base_url, &options.api_key_file) else {
        return Err("give --fake, or --base-url and --api-key-file".into());
    };
    let settings = GatewaySettings {
        base_url: base_url.clone(),
        api_key: std::fs::read_to_string(key)?.trim().into(),
        allow_http: options.allow_http,
        models: ModelNames {
            chat: options.chat_model.clone(),
            vision: options.vision_model.clone(),
            ocr: options.ocr_model.clone(),
            embeddings: None,
        },
        timeout: DEFAULT_TIMEOUT,
    };
    Ok(HttpModelGateway::new(&settings)?)
}

fn save(out: &Path, report: &Report) -> Result<(), Box<dyn Error>> {
    std::fs::create_dir_all(out)?;
    let json = serde_json::to_string_pretty(report)?;
    std::fs::write(out.join("report.json"), json + "\n")?;
    std::fs::write(out.join("summaries.md"), report.for_a_reader())?;
    Ok(())
}

async fn evaluate(options: &Options) -> Result<bool, Box<dyn Error>> {
    let set = EvaluationSet::open(Path::new(set::ROOT))?;
    let entries = set.select(&options.files)?;
    let renderer = WasmThumbnailRenderer::embedded(ThumbnailLimits::default())?
        .ok_or("build with RUSTDRIVE_THUMBNAIL_MODULE set: the set has pictures")?;
    let runner = if options.fake {
        Runner::fake(set.catalog(), renderer)
    } else {
        Runner::with_gateway(gateway(options)?, set.catalog(), renderer)
    };
    let mut results = Vec::new();
    for entry in entries {
        let result = runner.run(entry, set.read(entry)?).await?;
        println!("{}: {}", entry.path, result.outcome());
        results.push(result);
    }
    let report = Report::new(options.fake, results);
    println!("\n{}", report.table());
    if let Some(out) = &options.out {
        save(out, &report)?;
    }
    Ok(report.passed)
}

#[tokio::main]
async fn main() -> ExitCode {
    match evaluate(&Options::parse()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            println!("error: {err}");
            ExitCode::from(2)
        }
    }
}
