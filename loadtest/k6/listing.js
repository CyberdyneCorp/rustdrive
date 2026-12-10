// p99 folder listing (task 5.1, spec "Load targets"): every VU walks the seeded folder of
// `seed.listing_files` children page by page; each page is one sample of listing_duration.

import { listFolder } from './lib/api.js';
import { settings } from './lib/config.js';
import { constantVus, scenarioOptions, summaryWriter } from './lib/scenario.js';
import { tenant } from './lib/tenants.js';

const CHECKED = ['listing_p99_ms', 'max_5xx', 'max_failed_checks'];
const load = settings.profile.load.listing;

export const options = scenarioOptions(
  { listing: constantVus('listing', load.vus, load.duration) },
  CHECKED,
);

export function listing() {
  listFolder(tenant().seed.listing.folder_id, settings.profile.seed.page_size);
}

export const handleSummary = summaryWriter('listing', CHECKED);
