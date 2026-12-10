// Tests of tenants.js (and api.js's Retry-After reading), run by k6 without a server, from the repository root:
//
//   k6 run --quiet -e LOADTEST_URL=http://unused -e LOADTEST_TOKEN=unused \
//     -e LOADTEST_SEED=loadtest/k6/lib/testdata/seed-a.json \
//     -e LOADTEST_TENANTS=loadtest/k6/lib/testdata/tenants.json loadtest/k6/lib/tenants_test.js
//
// A failed assertion throws in the init context, so k6 exits nonzero.

import { retryAfterSeconds } from './api.js';
import { loadTenants, tenantOf, tenants } from './tenants.js';

function assertEqual(actual, expected, what) {
  const a = JSON.stringify(actual);
  const e = JSON.stringify(expected);
  if (a !== e) {
    throw new Error(`${what}: expected ${e}, got ${a}`);
  }
}

function assertThrows(call, what) {
  try {
    call();
  } catch (_) {
    return;
  }
  throw new Error(`${what}: no error`);
}

// LOADTEST_TENANTS: each entry's token (trimmed) with its own seed, in order.
assertEqual(tenants.map((t) => t.token), ['token-a', 'token-b'], 'tokens of the list');
assertEqual(tenants.map((t) => t.seed.uploads.folder_id), ['folder-a', 'folder-b'], 'seeds of the list');

// VUs take the tenants in turn; the init context (VU 0) gets the first.
const two = [{ token: 'a' }, { token: 'b' }];
assertEqual([0, 1, 2, 3, 4].map((vu) => tenantOf(two, vu).token), ['a', 'a', 'b', 'a', 'b'], 'round robin');

// A list must be non-empty and every entry complete.
const files = { t: 'tok\n', s: '{"uploads":{"folder_id":"f"}}' };
const read = (path) => files[path];
assertEqual(
  loadTenants([{ token_file: 't', seed: 's' }], read),
  [{ token: 'tok', seed: { uploads: { folder_id: 'f' } } }],
  'one tenant',
);
assertThrows(() => loadTenants([], read), 'an empty list');
assertThrows(() => loadTenants({}, read), 'not a list');
assertThrows(() => loadTenants([{ token_file: 't' }], read), 'an entry without seed');

// Retry-After in seconds; an HTTP-date, a negative or a missing value waits 5 s.
const after = (value) => retryAfterSeconds({ headers: value === undefined ? {} : { 'Retry-After': value } });
assertEqual(['2', '0', undefined, 'Wed, 21 Oct 2026 07:28:00 GMT', '-1'].map(after), [2, 0, 5, 5, 5], 'retry after');

export default function () {}
