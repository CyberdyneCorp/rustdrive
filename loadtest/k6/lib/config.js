// What every scenario reads from the environment (loadtest/README.md lists the variables).
// Files are opened in k6's init context; a relative path is taken from the directory k6 was
// started in ($PWD).

const DEFAULT_THRESHOLDS = '../../thresholds/compose.json';

function env(name, fallback) {
  const value = __ENV[name];
  return value === undefined || value === '' ? fallback : value;
}

function required(name) {
  const value = env(name);
  if (value === undefined) {
    throw new Error(`${name} must be set (see loadtest/README.md)`);
  }
  return value;
}

// An absolute path stays; a relative one is taken from $PWD, as a shell user expects (k6's
// open() would take it from this module's directory).
export function fromWorkingDir(path, pwd) {
  if (path.startsWith('/') || !pwd) {
    return path;
  }
  return `${pwd.replace(/\/+$/, '')}/${path}`;
}

function openJson(path) {
  return JSON.parse(open(fromWorkingDir(path, __ENV.PWD)));
}

function token() {
  const file = env('LOADTEST_TOKEN_FILE');
  const value = file === undefined ? required('LOADTEST_TOKEN') : open(fromWorkingDir(file, __ENV.PWD));
  return value.trim();
}

function thresholds() {
  const path = env('LOADTEST_THRESHOLDS');
  return path === undefined ? JSON.parse(open(DEFAULT_THRESHOLDS)) : openJson(path);
}

function parts() {
  const value = Number.parseInt(env('LOADTEST_PARTS', '1'), 10);
  if (!(value >= 1)) {
    throw new Error('LOADTEST_PARTS must be a positive integer');
  }
  return value;
}

export const settings = {
  url: required('LOADTEST_URL').replace(/\/+$/, ''),
  token: token(),
  seed: openJson(required('LOADTEST_SEED')),
  profile: thresholds(),
  // How many k6 processes (kind Job pods) share the load; each runs its share of the VUs.
  parts: parts(),
  summaryPath: env('LOADTEST_SUMMARY', 'summary.json'),
  runId: env('LOADTEST_RUN_ID', `${Date.now().toString(36)}-${Math.floor(Math.random() * 1e9).toString(36)}`),
};

// This process's share of `vus`: at least one.
export function share(vus, count) {
  return Math.max(1, Math.ceil(vus / count));
}
