// Aggregate encrypted download throughput (task 5.1, spec "Load targets"): every VU downloads
// the seeded large files in turn. Each byte is decrypted by the serving API node, so the rate
// is what the encryption pipeline delivers. With several k6 processes (LOADTEST_PARTS),
// merge_summaries.py adds their bytes.

import { download as downloadFile } from './lib/api.js';
import { settings } from './lib/config.js';
import { constantVus, scenarioOptions, summaryWriter } from './lib/scenario.js';
import { tenant } from './lib/tenants.js';

const CHECKED = ['download_mb_per_s', 'max_5xx', 'max_failed_checks'];
const load = settings.profile.load.download;

export const options = scenarioOptions(
  { download: constantVus('download', load.vus, load.duration) },
  CHECKED,
);

export function download() {
  const files = tenant().seed.download.files;
  downloadFile(files[(__VU + __ITER) % files.length]);
}

export const handleSummary = summaryWriter('download', CHECKED);
