// Concurrent small uploads into one organization (quotas task 3.9): every upload commits on the
// same usage counter, so this is where a hot counter row would show. Each virtual user uploads
// into a folder of its own, because uploads into one folder already wait for each other on the
// folder's row. The report's `upload_p95_ms` is compared between runs with and without a plan
// table by loadtest/local/quota-overhead.sh, and with thumbnails on and off by
// loadtest/local/thumbnail-load.sh; 5xx answers and failed checks are targets here. The
// profile's `seed.upload_ext` names the files (`bin` by default; `jpg` makes them qualify for a
// thumbnail).

import http from 'k6/http';
import { fail, sleep } from 'k6';

import { upload as uploadFile } from './lib/api.js';
import { freshBody } from './lib/body.js';
import { settings } from './lib/config.js';
import { constantVus, scenarioOptions, summaryWriter } from './lib/scenario.js';
import { tenant } from './lib/tenants.js';

const CHECKED = ['max_5xx', 'max_failed_checks'];
const load = settings.profile.load.quota_uploads;
const body = freshBody(settings.profile.seed.upload_kib);
const ext = settings.profile.seed.upload_ext || 'bin';

export const options = Object.assign(
  { setupTimeout: '180s' },
  scenarioOptions({ upload: constantVus('upload', load.vus, load.duration) }, CHECKED),
);

// The JSON of a setup request, which must succeed.
function json(res) {
  if (res.status >= 300) {
    fail(`setup: HTTP ${res.status} ${res.body}`);
  }
  return res.json();
}

// The folder of each virtual user, in the member's personal drive.
export function setup() {
  const headers = { Authorization: `Bearer ${tenant().token}`, 'Content-Type': 'application/json' };
  const { drives } = json(http.get(`${settings.url}/v1/drives`, { headers }));
  const parentId = drives.find((drive) => drive.kind === 'personal').rootId;
  const folders = [];
  for (let i = 0; i < load.vus; i += 1) {
    const folder = { name: `${settings.runId}-${i}`, parentId, kind: 'folder' };
    folders.push(json(http.post(`${settings.url}/v1/files`, JSON.stringify(folder), { headers })).id);
  }
  return folders;
}

export function upload(folders) {
  // The first connections open over a second, not all in one accept queue.
  if (__ITER === 0) {
    sleep(__VU / load.vus);
  }
  uploadFile(folders[__VU - 1], `${__ITER}.${ext}`, body(__ITER));
}

export const handleSummary = summaryWriter('quota_uploads', CHECKED);
