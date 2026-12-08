// k6 options and the summary writer of a scenario, from the profile in the thresholds file.

import { settings } from './config.js';
import { constantVus as executor } from './executor.js';
import { buildReport, k6Thresholds, renderText } from './report.js';

// A scenario running this process's share of `vus` for `duration` (see executor.js).
export function constantVus(exec, vus, duration) {
  return executor(exec, vus, duration, settings.parts);
}

export function scenarioOptions(scenarios, checked) {
  return {
    scenarios,
    thresholds: k6Thresholds(settings.profile.thresholds, checked, settings.parts),
    summaryTrendStats: ['avg', 'p(50)', 'p(95)', 'p(99)', 'max', 'count'],
  };
}

// k6's handleSummary: writes the report to $LOADTEST_SUMMARY and a short text to stdout.
export function summaryWriter(scenario, checked) {
  return (data) => {
    const report = buildReport(data, {
      scenario,
      profile: settings.profile,
      parts: settings.parts,
      checked,
    });
    return {
      [settings.summaryPath]: `${JSON.stringify(report, null, 2)}\n`,
      stdout: renderText(report),
    };
  };
}
