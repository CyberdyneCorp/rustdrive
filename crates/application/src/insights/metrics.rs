//! The metrics of AI insights (`deploy/observability/metrics.yaml`, AI16, task 3.9), all on the
//! worker. No label names a tenant, a file or a model.

use std::time::Duration;

use metrics::{counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram};

use crate::ports::model_gateway::{GatewayError, ModelOperation, TokenUsage};

pub const REQUESTS: &str = "rustdrive_ai_requests_total";
pub const DURATION: &str = "rustdrive_ai_request_duration_seconds";
pub const TOKENS: &str = "rustdrive_ai_tokens_total";
pub const WAITING: &str = "rustdrive_ai_waiting";
pub const GATEWAY_UP: &str = "rustdrive_ai_gateway_up";

/// Buckets of [`DURATION`], in seconds (the contract's): up to the gateway's time limit.
pub const DURATION_BUCKETS: &[f64] = &[0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 40.0, 80.0, 120.0];

/// The operations of release 1 that a file is sent for.
const MODEL_OPERATIONS: [ModelOperation; 3] = [
    ModelOperation::DescribeText,
    ModelOperation::DescribePicture,
    ModelOperation::Transcribe,
];
const PROBE: &str = "probe";
const OK: &str = "ok";
/// The `outcome` label of [`REQUESTS`]: `ok`, or the class of the [`GatewayError`].
pub const OUTCOMES: [&str; 8] = [
    OK,
    "unreachable",
    "timed_out",
    "unavailable",
    "key_refused",
    "refused",
    "bad_answer",
    "not_configured",
];

/// What was asked: the `operation` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    /// A model, about a file.
    Model(ModelOperation),
    /// Whether the gateway answers, with a built-in sample.
    Probe,
}

impl Asked {
    fn as_str(self) -> &'static str {
        match self {
            Self::Model(operation) => operation.as_str(),
            Self::Probe => PROBE,
        }
    }
}

/// Describes every metric and lists the counters and the queue at zero, so a worker's `/metrics`
/// shows them before the first request, and with the feature off.
pub fn register_metrics() {
    describe_counter!(
        REQUESTS,
        "Requests to the model gateway, by operation and outcome"
    );
    describe_histogram!(
        DURATION,
        metrics::Unit::Seconds,
        "Duration of one request to the model gateway"
    );
    describe_counter!(
        TOKENS,
        "Tokens the model gateway counted, by operation and direction"
    );
    describe_gauge!(WAITING, "Files waiting for the model gateway");
    describe_gauge!(
        GATEWAY_UP,
        "1 while files are sent to the model gateway, 0 while this node holds them back"
    );
    let files = MODEL_OPERATIONS.map(Asked::Model);
    for asked in files.into_iter().chain([Asked::Probe]) {
        for outcome in OUTCOMES {
            counter!(REQUESTS, "operation" => asked.as_str(), "outcome" => outcome).absolute(0);
        }
    }
    for operation in MODEL_OPERATIONS {
        for direction in ["input", "output"] {
            counter!(TOKENS, "operation" => operation.as_str(), "direction" => direction)
                .absolute(0);
        }
    }
    set_waiting(0);
}

/// Counts and times one request.
pub(crate) fn record_request(asked: Asked, error: Option<&GatewayError>, took: Duration) {
    let outcome = error.map_or(OK, GatewayError::class);
    counter!(REQUESTS, "operation" => asked.as_str(), "outcome" => outcome).increment(1);
    histogram!(DURATION, "operation" => asked.as_str()).record(took.as_secs_f64());
}

pub(crate) fn record_tokens(operation: ModelOperation, tokens: TokenUsage) {
    for (direction, count) in [("input", tokens.input), ("output", tokens.output)] {
        counter!(TOKENS, "operation" => operation.as_str(), "direction" => direction)
            .increment(count);
    }
}

/// How many files wait on the shard: set by the holder of `ai.sweep`, 0 on every other node.
#[allow(
    clippy::cast_precision_loss,
    reason = "gauges are f64; the count stays far below 2^53"
)]
pub(crate) fn set_waiting(files: u64) {
    gauge!(WAITING).set(files as f64);
}

/// Whether this node sends files to the gateway.
pub fn set_gateway_up(up: bool) {
    gauge!(GATEWAY_UP).set(if up { 1.0 } else { 0.0 });
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::AnswerProblem;

    use super::*;

    /// The contract's entries owned by `ai-insights`: name and lines.
    fn contract() -> Vec<(&'static str, Vec<&'static str>)> {
        let text = include_str!("../../../../deploy/observability/metrics.yaml");
        let entries = text.split("\n  - name: ").skip(1);
        entries
            .map(|entry| entry.lines().map(str::trim).collect::<Vec<_>>())
            .filter(|lines| lines.contains(&"owner: ai-insights"))
            .map(|lines| (lines[0], lines))
            .collect()
    }

    fn rendered(record: impl FnOnce()) -> String {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, record);
        recorder.handle().render()
    }

    #[test]
    fn the_contract_lists_the_metrics_with_our_labels_and_buckets() {
        let contract = contract();
        let mut names: Vec<&str> = contract.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(names, [GATEWAY_UP, DURATION, REQUESTS, TOKENS, WAITING]);
        let has = |name: &str, line: &str| {
            let (_, lines) = contract.iter().find(|(n, _)| *n == name).unwrap();
            assert!(lines.contains(&line), "{name}: {line}: {lines:?}");
        };
        let operations = MODEL_OPERATIONS.map(ModelOperation::as_str).join(", ");
        has(REQUESTS, &format!("operation: [{operations}, {PROBE}]"));
        has(REQUESTS, &format!("outcome: [{}]", OUTCOMES.join(", ")));
        has(DURATION, &format!("operation: [{operations}, {PROBE}]"));
        has(TOKENS, &format!("operation: [{operations}]"));
        has(TOKENS, "direction: [input, output]");
        let (_, lines) = contract.iter().find(|(n, _)| *n == DURATION).unwrap();
        let buckets = lines.iter().find_map(|l| l.strip_prefix("buckets: "));
        let buckets = buckets.unwrap().trim_matches(['[', ']']).split(", ");
        let buckets: Vec<f64> = buckets.map(|b| b.parse().unwrap()).collect();
        assert_eq!(buckets, DURATION_BUCKETS);
    }

    #[test]
    fn every_class_of_error_is_an_outcome() {
        let usage = TokenUsage::default();
        let problem = AnswerProblem::Empty;
        let errors = [
            GatewayError::Unreachable,
            GatewayError::TimedOut,
            GatewayError::Unavailable {
                status: 503,
                retry_after: None,
            },
            GatewayError::KeyRefused { status: 401 },
            GatewayError::Refused { status: 400 },
            GatewayError::BadAnswer { problem, usage },
            GatewayError::NotConfigured(ModelOperation::Embed),
        ];
        assert_eq!(errors.map(|e| e.class()), OUTCOMES[1..]);
    }

    #[test]
    fn registration_exposes_every_unconditional_series() {
        let rendered = rendered(register_metrics);
        for (name, lines) in contract() {
            let conditional = lines.iter().any(|l| l.starts_with("condition:"));
            let exposed = rendered.lines().any(|l| l.starts_with(name));
            assert_eq!(exposed, !conditional, "{name}");
        }
    }

    #[test]
    fn requests_and_tokens_are_counted() {
        let rendered = rendered(|| {
            let describe = Asked::Model(ModelOperation::DescribeText);
            record_request(describe, None, Duration::from_secs(2));
            record_request(describe, Some(&GatewayError::TimedOut), Duration::ZERO);
            record_request(Asked::Probe, None, Duration::ZERO);
            let tokens = TokenUsage {
                input: 40,
                output: 5,
            };
            record_tokens(ModelOperation::DescribeText, tokens);
            set_waiting(3);
            set_gateway_up(false);
        });
        for series in [
            format!("{REQUESTS}{{operation=\"describe_text\",outcome=\"ok\"}} 1"),
            format!("{REQUESTS}{{operation=\"describe_text\",outcome=\"timed_out\"}} 1"),
            format!("{REQUESTS}{{operation=\"probe\",outcome=\"ok\"}} 1"),
            format!("{TOKENS}{{operation=\"describe_text\",direction=\"input\"}} 40"),
            format!("{WAITING} 3"),
            format!("{GATEWAY_UP} 0"),
        ] {
            assert!(rendered.contains(&series), "{series}: {rendered}");
        }
    }
}
