// The tenants a scenario loads (phase 8, task 8.3). By default one: the member of
// LOADTEST_TOKEN(_FILE) with the seed of LOADTEST_SEED. LOADTEST_TENANTS names a JSON list of
// `{"token_file": ..., "seed": ...}` (paths as the other LOADTEST_* files), one per organization
// seed.py seeded, for instance one on each shard; virtual user N then acts as tenant
// N mod count, so every tenant gets its share of each scenario's VUs.
//
// Files are opened in k6's init context, so `tenant()` only picks among loaded tenants.

import { fromWorkingDir, settings } from './config.js';

function openText(path) {
  return open(fromWorkingDir(path, __ENV.PWD));
}

// The tenants of a LOADTEST_TENANTS list, as `{token, seed}`; `read` opens a file.
export function loadTenants(list, read) {
  if (!Array.isArray(list) || list.length === 0) {
    throw new Error('LOADTEST_TENANTS must name a non-empty JSON list');
  }
  return list.map((entry, index) => {
    if (!entry.token_file || !entry.seed) {
      throw new Error(`LOADTEST_TENANTS entry ${index} needs token_file and seed`);
    }
    return { token: read(entry.token_file).trim(), seed: JSON.parse(read(entry.seed)) };
  });
}

// The tenant of virtual user `vu` (1-based; 0 in the init context).
export function tenantOf(tenants, vu) {
  return tenants[Math.max(vu - 1, 0) % tenants.length];
}

const path = __ENV.LOADTEST_TENANTS;
export const tenants = path
  ? loadTenants(JSON.parse(openText(path)), openText)
  : [{ token: settings.token, seed: settings.seed }];

// This virtual user's tenant.
export function tenant() {
  return tenantOf(tenants, __VU);
}
