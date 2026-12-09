// k6 scenario executors, as pure functions so report_test.js checks them without a server.

// The longest a request may take: downloads of a few hundred MiB on a busy node take longer than
// k6's 60 s default.
export const LONG_REQUEST = '600s';

// This process's share of `vus`: at least one.
export function share(vus, count) {
  return Math.max(1, Math.ceil(vus / count));
}

// A scenario running this process's share of `vus` for `duration`. Iterations in flight at the
// end may run for up to LONG_REQUEST (k6 cuts them off after 30 s by default), so every download
// started is finished and counted: the download rate divides whole-file bytes by the run's
// duration, which then includes the time those downloads took.
export function constantVus(exec, vus, duration, parts) {
  return {
    executor: 'constant-vus',
    exec,
    vus: share(vus, parts),
    duration,
    gracefulStop: LONG_REQUEST,
  };
}
