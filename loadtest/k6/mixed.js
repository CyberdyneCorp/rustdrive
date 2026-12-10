// The mixed scenario: listings, downloads and small simple uploads at once, the steady load
// the chaos harness (loadtest/chaos) and rolling restarts run under. Only the listing p99, the
// 5xx count and failed checks are targets here; the download rate is reported, not checked,
// because the other traffic shares the nodes.

import crypto from 'k6/crypto';

import { download as downloadFile, listFolder, upload as uploadFile } from './lib/api.js';
import { settings } from './lib/config.js';
import { constantVus, scenarioOptions, summaryWriter } from './lib/scenario.js';
import { tenant } from './lib/tenants.js';

const CHECKED = ['listing_p99_ms', 'max_5xx', 'max_failed_checks'];
const load = settings.profile.load.mixed;

export const options = scenarioOptions(
  {
    listing: constantVus('listing', load.listing_vus, load.duration),
    download: constantVus('download', load.download_vus, load.duration),
    upload: constantVus('upload', load.upload_vus, load.duration),
  },
  CHECKED,
);

// One random body per VU; its first 8 bytes change on every iteration, so the tenant's
// deduplication never folds two uploads into one blob.
const body = new Uint8Array(crypto.randomBytes(settings.profile.seed.upload_kib * 1024));

function stamp(iteration) {
  let value = iteration;
  for (let i = 0; i < 8; i += 1) {
    body[i] = value & 0xff;
    value = Math.floor(value / 256);
  }
}

export function listing() {
  listFolder(tenant().seed.listing.folder_id, settings.profile.seed.page_size);
}

export function download() {
  const files = tenant().seed.download.files;
  downloadFile(files[(__VU + __ITER) % files.length]);
}

export function upload() {
  stamp(__ITER);
  uploadFile(tenant().seed.uploads.folder_id, `${settings.runId}-${__VU}-${__ITER}.bin`, body.buffer);
}

export const handleSummary = summaryWriter('mixed', CHECKED);
