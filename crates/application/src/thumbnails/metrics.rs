//! The thumbnail metrics (`deploy/observability/metrics.yaml`, thumbnails TH13, task 3.8).
//!
//! The `thumbnail` job counts each decode by how it ended and times it; the request counts
//! each answer to a readable file: the picture, a job to wait for, or none. No label names a
//! tenant or a file.

use std::time::Duration;

use metrics::{counter, describe_counter, describe_histogram, histogram};
use rustdrive_domain::ThumbnailReason;

pub const MADE: &str = "rustdrive_thumbnails_made_total";
pub const DURATION: &str = "rustdrive_thumbnail_duration_seconds";
pub const REQUESTS: &str = "rustdrive_thumbnail_requests_total";

/// Buckets of [`DURATION`], in seconds (the contract's): up to the longest decode allowed.
pub const DURATION_BUCKETS: &[f64] = &[0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];

/// The `outcome` label of [`MADE`]: `ready`, or why there is no picture.
pub const OUTCOMES: [&str; 8] = [
    READY,
    "unsupported",
    "damaged",
    "too_large",
    "memory",
    "timeout",
    "crashed",
    "error",
];
const READY: &str = "ready";

/// How a request was answered: the `result` label of [`REQUESTS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestResult {
    /// The picture was there.
    Hit,
    /// A job makes it; ask again.
    Pending,
    /// None will be made (refused, failed recently, off, or the file does not qualify).
    None,
}

impl RequestResult {
    pub const ALL: [Self; 3] = [Self::Hit, Self::Pending, Self::None];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Pending => "pending",
            Self::None => "none",
        }
    }
}

/// Describes the worker's thumbnail metrics and lists every outcome at zero, so a worker's
/// `/metrics` shows them before its first decode.
pub fn register_worker_metrics() {
    describe_counter!(MADE, "Thumbnail decodes, by how they ended");
    describe_histogram!(
        DURATION,
        metrics::Unit::Seconds,
        "Duration of one thumbnail decode, the file's read included"
    );
    for outcome in OUTCOMES {
        counter!(MADE, "outcome" => outcome).absolute(0);
    }
}

/// Describes the request counter and lists every result at zero (the API's nodes).
pub fn register_api_metrics() {
    describe_counter!(REQUESTS, "Thumbnail requests for readable files, by answer");
    for result in RequestResult::ALL {
        counter!(REQUESTS, "result" => result.as_str()).absolute(0);
    }
}

/// Counts a decode that made a picture (`None`) or ended with `reason`, and its duration.
pub(crate) fn record_decode(reason: Option<ThumbnailReason>, took: Duration) {
    let outcome = reason.map_or(READY, ThumbnailReason::as_str);
    counter!(MADE, "outcome" => outcome).increment(1);
    histogram!(DURATION).record(took.as_secs_f64());
}

/// Counts a decode that failed for a reason that is not the file's (storage, the sandbox).
pub(crate) fn record_error() {
    counter!(MADE, "outcome" => ThumbnailReason::Error.as_str()).increment(1);
}

/// Counts one answer to a request.
pub(crate) fn record_request(result: RequestResult) {
    counter!(REQUESTS, "result" => result.as_str()).increment(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(name, labels values line, has a condition, buckets)` of each contract metric owned by
    /// `thumbnails`.
    fn contract() -> Vec<(String, String, bool, Option<Vec<f64>>)> {
        let text = include_str!("../../../../deploy/observability/metrics.yaml");
        text.split("\n  - name: ")
            .skip(1)
            .filter(|entry| entry.lines().any(|l| l.trim() == "owner: thumbnails"))
            .map(|entry| {
                let name = entry.lines().next().unwrap().trim().to_owned();
                let values = entry
                    .lines()
                    .find(|l| l.trim().starts_with("outcome:") || l.trim().starts_with("result:"))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let buckets = entry
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("buckets: "))
                    .map(|list| {
                        list.trim_matches(['[', ']'])
                            .split(", ")
                            .map(|b| b.parse().unwrap())
                            .collect()
                    });
                (name, values, entry.contains("\n    condition:"), buckets)
            })
            .collect()
    }

    #[test]
    fn the_contract_lists_the_thumbnail_metrics_with_our_labels_and_buckets() {
        let contract = contract();
        let mut names: Vec<&str> = contract.iter().map(|(n, ..)| n.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, [DURATION, REQUESTS, MADE]);
        for (name, values, _, buckets) in &contract {
            match name.as_str() {
                MADE => assert_eq!(values, &format!("outcome: [{}]", OUTCOMES.join(", "))),
                REQUESTS => assert_eq!(values, "result: [hit, pending, none]"),
                _ => assert_eq!(buckets.as_deref(), Some(DURATION_BUCKETS)),
            }
        }
        let reasons: Vec<&str> = ThumbnailReason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(OUTCOMES[1..].len(), reasons.len());
        for reason in reasons {
            assert!(OUTCOMES.contains(&reason), "{reason}");
        }
    }

    #[test]
    fn registration_exposes_every_unconditional_series() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, || {
            register_worker_metrics();
            register_api_metrics();
        });
        let rendered = recorder.handle().render();
        for (name, _, conditional, _) in contract() {
            let exposed = rendered.lines().any(|l| l.starts_with(name.as_str()));
            assert_eq!(exposed, !conditional, "{name}");
        }
        for outcome in OUTCOMES {
            let series = format!("{MADE}{{outcome=\"{outcome}\"}} 0");
            assert!(rendered.contains(&series), "{rendered}");
        }
    }

    #[test]
    fn decodes_and_requests_are_counted() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, || {
            record_decode(None, Duration::from_millis(20));
            record_decode(Some(ThumbnailReason::Damaged), Duration::from_millis(5));
            record_error();
            record_request(RequestResult::Pending);
            record_request(RequestResult::Pending);
        });
        let rendered = recorder.handle().render();
        for series in [
            format!("{MADE}{{outcome=\"ready\"}} 1"),
            format!("{MADE}{{outcome=\"damaged\"}} 1"),
            format!("{MADE}{{outcome=\"error\"}} 1"),
            format!("{REQUESTS}{{result=\"pending\"}} 2"),
            format!("{DURATION}_count 2"),
        ] {
            assert!(rendered.contains(&series), "{series}: {rendered}");
        }
    }
}
