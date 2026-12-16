// Tests of report.js and executor.js, run by k6 without a server:
//
//   k6 run --quiet loadtest/k6/lib/report_test.js
//
// A failed assertion throws in the init context, so k6 exits nonzero.

import { constantVus, LONG_REQUEST, share } from './executor.js';
import { buildReport, evaluate, k6Thresholds, passes, renderText } from './report.js';

function assertEqual(actual, expected, what) {
  const a = JSON.stringify(actual);
  const e = JSON.stringify(expected);
  if (a !== e) {
    throw new Error(`${what}: expected ${e}, got ${a}`);
  }
}

const LIMITS = { listing_p99_ms: 150, download_mb_per_s: 500, max_5xx: 0, max_failed_checks: 0 };

function data(metrics, durationMs) {
  const wrapped = {};
  for (const [name, values] of Object.entries(metrics)) {
    wrapped[name] = { values };
  }
  return { metrics: wrapped, state: { testRunDurationMs: durationMs } };
}

// Strict limits for latency, inclusive limits for counts, at-least for throughput.
assertEqual(passes('listing_p99_ms', 149.9, 150), true, 'p99 under the limit');
assertEqual(passes('listing_p99_ms', 150, 150), false, 'p99 at the limit');
assertEqual(passes('max_5xx', 0, 0), true, 'no 5xx within a zero budget');
assertEqual(passes('max_5xx', 1, 0), false, 'one 5xx over a zero budget');
assertEqual(passes('download_mb_per_s', 500, 500), true, 'throughput at the target');
assertEqual(passes('download_mb_per_s', 499.9, 500), false, 'throughput under the target');
assertEqual(passes('listing_p99_ms', null, 150), false, 'no listing measured fails');

// A download run: 10 s, 6 GB whole downloads → 600 MB/s.
const download = buildReport(
  data(
    {
      http_reqs: { count: 24 },
      http_5xx: { count: 0 },
      checks: { fails: 0, passes: 48 },
      download_bytes: { count: 6e9 },
    },
    10000,
  ),
  {
    scenario: 'download',
    profile: { name: 'reference', thresholds: LIMITS },
    parts: 1,
    checked: ['download_mb_per_s', 'max_5xx', 'max_failed_checks'],
  },
);
assertEqual(download.download_mb_per_s, 600, 'aggregate MB/s');
assertEqual(download.listing_p99_ms, null, 'no listing in a download run');
assertEqual(download.upload_p95_ms, null, 'no upload in a download run');
assertEqual(download.passed, true, 'download run passes');
assertEqual(Object.keys(download.thresholds), ['download_mb_per_s', 'max_5xx', 'max_failed_checks'], 'checked targets only');

// A listing run with a slow p99 and one 5xx fails both targets.
const listing = buildReport(
  data(
    {
      http_reqs: { count: 1000 },
      http_5xx: { count: 1 },
      checks: { fails: 1, passes: 999 },
      listing_duration: { 'p(99)': 151.23456, count: 999 },
    },
    60000,
  ),
  {
    scenario: 'listing',
    profile: { name: 'reference', thresholds: LIMITS },
    parts: 1,
    checked: ['listing_p99_ms', 'max_5xx', 'max_failed_checks'],
  },
);
assertEqual(listing.listing_p99_ms, 151.235, 'p99 rounded to µs');
assertEqual(listing.thresholds.listing_p99_ms.ok, false, 'p99 over the limit');
assertEqual(listing.thresholds.max_5xx, { limit: 0, value: 1, ok: false }, '5xx verdict');
assertEqual(listing.passed, false, 'listing run fails');
if (!renderText(listing).includes('FAIL listing_p99_ms: 151.235 (limit 150)')) {
  throw new Error(`text report: ${renderText(listing)}`);
}

assertEqual(
  evaluate({ http_5xx: 3 }, { max_5xx: 5 }, ['max_5xx']),
  { max_5xx: { limit: 5, value: 3, ok: true } },
  'a nonzero 5xx budget',
);

const uploading = buildReport(
  data({ upload_duration: { 'p(95)': 12.34567 }, uploads: { count: 3 } }, 1000),
  { scenario: 'quota_uploads', profile: { name: 'quotas', thresholds: LIMITS }, parts: 1, checked: [] },
);
assertEqual([uploading.uploads, uploading.upload_p95_ms], [3, 12.346], 'upload p95 rounded to µs');

// k6 thresholds: the aggregate download target only when one process carries the whole load.
assertEqual(
  k6Thresholds(LIMITS, ['download_mb_per_s', 'max_5xx', 'max_failed_checks'], 1),
  { download_bytes: ['rate>=500000000'], http_5xx: ['count<=0'], checks: ['rate==1'] },
  'thresholds of one process',
);
assertEqual(
  k6Thresholds(LIMITS, ['listing_p99_ms', 'download_mb_per_s'], 3),
  { listing_duration: ['p(99)<150'] },
  'thresholds of one of three processes',
);
assertEqual(
  k6Thresholds(Object.assign({}, LIMITS, { max_failed_checks: 5 }), ['max_failed_checks'], 1),
  {},
  'a nonzero failed-check budget is left to the report',
);

// Downloads in flight at the end finish and count: an executor stops them no sooner than a
// request may take, or the last file of every VU would be dropped while its time still counts.
assertEqual(
  constantVus('download', 48, '10m', 1),
  { executor: 'constant-vus', exec: 'download', vus: 48, duration: '10m', gracefulStop: LONG_REQUEST },
  'a download executor waits for downloads in flight',
);
assertEqual(Number.parseInt(LONG_REQUEST, 10) >= 600, true, 'requests may take ten minutes');
assertEqual(constantVus('listing', 48, '10m', 5).vus, 10, 'one of five processes runs a fifth');
assertEqual(share(1, 4), 1, 'every process runs at least one VU');

export const options = { vus: 1, iterations: 1 };

export default function () {}
