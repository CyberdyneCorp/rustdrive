//! The history `rustdrive tui --demo` starts with, so Home's charts have something to draw: a
//! few minutes of transfers and an hour of change-feed activity before the console started.
//!
//! The values are fixed and placed relative to the console's own clock, so frames stay stable.

use super::{BUCKETS, State, THROUGHPUT_BUCKET};

/// Upload rate in KiB/s per 5 s bucket, oldest first: idle, then a large upload ramping up,
/// holding with some jitter and tailing off, and a second smaller one still running.
const UP_KIB_PER_SECOND: [u64; BUCKETS] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 380, 920, 1_460, 1_880, 2_140, 2_310, 2_260, 2_390,
    2_180, 2_450, 2_520, 2_330, 2_410, 2_600, 2_480, 2_250, 1_900, 1_320, 640, 180, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 120, 560, 1_040, 1_380, 1_520, 1_470, 1_610, 1_550, 1_420, 1_580, 1_660, 1_500,
    1_390, 1_450, 1_530, 1_480, 1_410,
];

/// Download rate in KiB/s per 5 s bucket, oldest first: a few short bursts (previews and a
/// sync) on a quiet line.
const DOWN_KIB_PER_SECOND: [u64; BUCKETS] = [
    0, 0, 0, 0, 0, 260, 1_840, 3_120, 2_760, 900, 120, 0, 0, 0, 0, 0, 0, 0, 0, 60, 80, 40, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 340, 2_210, 3_480, 3_650, 3_320, 2_940, 1_180, 260, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 70, 430, 520, 380, 210,
];

/// Change-feed events per minute over the last hour, oldest first: a quiet baseline, a burst
/// about 45 minutes ago, a bigger one half an hour ago and a steady trickle since.
const EVENTS_PER_MINUTE: [u64; BUCKETS] = [
    0, 1, 0, 0, 1, 2, 1, 0, 0, 1, 0, 0, 1, 3, 5, 4, 2, 1, 0, 1, 0, 0, 0, 1, 1, 0, 2, 1, 0, 0, 1, 2,
    4, 6, 3, 2, 1, 0, 1, 0, 0, 1, 0, 0, 1, 1, 2, 1, 0, 0, 1, 0, 2, 3, 2, 1, 0, 1, 2, 1,
];

/// Fills Home's throughput and activity series with the demo's history, ending at the bucket of
/// Home's current time.
pub fn seed(home: &mut State) {
    let bytes = |rates: &[u64]| -> Vec<u64> {
        rates
            .iter()
            .map(|kib| kib * 1024 * THROUGHPUT_BUCKET.as_secs())
            .collect()
    };
    let now = home.now;
    home.up.seed(now, &bytes(&UP_KIB_PER_SECOND));
    home.down.seed(now, &bytes(&DOWN_KIB_PER_SECOND));
    home.events.seed(now, &EVENTS_PER_MINUTE);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_demo_history_fills_the_window_and_ends_now() {
        let mut home = State::default();
        seed(&mut home);
        let events = home.events.samples(Duration::ZERO);
        assert_eq!(events, EVENTS_PER_MINUTE);
        let total: u64 = events.iter().sum();
        assert!((40..=80).contains(&total), "{total}");
        let up = home.up.samples(Duration::ZERO);
        assert_eq!(up[BUCKETS - 1], 1_410 * 1024 * 5, "the upload still runs");
        // Five minutes later the throughput history has slid out; the hour of activity has not.
        let later = Duration::from_mins(5);
        assert_eq!(home.up.samples(later).iter().sum::<u64>(), 0);
        assert_eq!(home.events.recent(later, BUCKETS), total - 2);
    }
}
