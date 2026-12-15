// The report a scenario writes (summary.json): the numbers the load targets name, each checked
// target with its limit, and whether all passed. Pure functions of k6's end-of-test data, so
// report_test.js runs them without a server. loadtest/k6/lib/merge_summaries.py applies the same
// rules to the reports of several k6 processes.

// Each target: the report value it limits, and how.
export const TARGETS = {
  listing_p99_ms: { value: 'listing_p99_ms', below: true },
  download_mb_per_s: { value: 'download_mb_per_s', below: false },
  max_5xx: { value: 'http_5xx', below: true, inclusive: true },
  max_failed_checks: { value: 'checks_failed', below: true, inclusive: true },
};

const MB = 1e6;

function metric(data, name, stat) {
  const found = data.metrics[name];
  return found && found.values[stat] !== undefined ? found.values[stat] : null;
}

function round(value, digits) {
  return value === null ? null : Number(value.toFixed(digits));
}

// The measured values: durations in ms, throughput in MB/s (10^6 bytes) over the whole run.
export function measure(data) {
  const seconds = data.state.testRunDurationMs / 1000;
  const bytes = metric(data, 'download_bytes', 'count') ?? 0;
  return {
    duration_s: round(seconds, 3),
    requests: metric(data, 'http_reqs', 'count') ?? 0,
    http_5xx: metric(data, 'http_5xx', 'count') ?? 0,
    checks_failed: metric(data, 'checks', 'fails') ?? 0,
    listing_pages: metric(data, 'listing_duration', 'count') ?? 0,
    listing_p99_ms: round(metric(data, 'listing_duration', 'p(99)'), 3),
    download_bytes: bytes,
    download_mb_per_s: seconds > 0 ? round(bytes / MB / seconds, 3) : 0,
    uploads: metric(data, 'uploads', 'count') ?? 0,
    upload_p95_ms: round(metric(data, 'upload_duration', 'p(95)'), 3),
  };
}

export function passes(target, value, limit) {
  const rule = TARGETS[target];
  if (value === null || value === undefined) {
    return false;
  }
  if (!rule.below) {
    return value >= limit;
  }
  return rule.inclusive ? value <= limit : value < limit;
}

// Each checked target with its limit, the measured value and the verdict.
export function evaluate(values, limits, checked) {
  const verdicts = {};
  for (const target of checked) {
    const value = values[TARGETS[target].value];
    verdicts[target] = { limit: limits[target], value, ok: passes(target, value, limits[target]) };
  }
  return verdicts;
}

export function buildReport(data, run) {
  const values = measure(data);
  const thresholds = evaluate(values, run.profile.thresholds, run.checked);
  return Object.assign(
    { scenario: run.scenario, profile: run.profile.name, parts: run.parts },
    values,
    { thresholds, passed: Object.values(thresholds).every((t) => t.ok) },
  );
}

export function renderText(report) {
  const lines = [`${report.scenario} (${report.profile}): ${report.passed ? 'PASSED' : 'FAILED'}`];
  for (const [target, verdict] of Object.entries(report.thresholds)) {
    lines.push(`  ${verdict.ok ? 'ok  ' : 'FAIL'} ${target}: ${verdict.value} (limit ${verdict.limit})`);
  }
  lines.push(`  ${report.requests} requests, ${report.listing_pages} listing pages, ` +
    `${report.download_bytes} bytes downloaded, ${report.uploads} uploads in ${report.duration_s} s`);
  return `${lines.join('\n')}\n`;
}

// k6 thresholds for the same targets, so k6's exit code agrees with the report. Left to the
// report: the aggregate download target with several k6 processes (merge_summaries.py checks
// it; one process carries only its share of the load), and a nonzero failed-check budget (k6
// has no count of failed checks).
export function k6Thresholds(limits, checked, parts) {
  const rules = {
    listing_p99_ms: ['listing_duration', `p(99)<${limits.listing_p99_ms}`],
    download_mb_per_s: parts > 1 ? null : ['download_bytes', `rate>=${limits.download_mb_per_s * MB}`],
    max_5xx: ['http_5xx', `count<=${limits.max_5xx}`],
    max_failed_checks: limits.max_failed_checks === 0 ? ['checks', 'rate==1'] : null,
  };
  const thresholds = {};
  for (const target of checked) {
    const rule = rules[target];
    if (rule) {
      thresholds[rule[0]] = [rule[1]];
    }
  }
  return thresholds;
}
