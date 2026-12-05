//! The time source. Use cases never read the system clock directly, so tests control time.

use std::fmt;

use rustdrive_domain::Timestamp;

pub trait Clock: Send + Sync + fmt::Debug {
    fn now(&self) -> Timestamp;
}

/// The real clock (in-process adapter), at the store's precision: Postgres keeps microseconds,
/// so a record a use case returns carries the same time as the row read back later. (Linux
/// clocks give nanoseconds; an answer to a create would otherwise disagree with the next read.)
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        to_micros(Timestamp::now_utc())
    }
}

fn to_micros(at: Timestamp) -> Timestamp {
    let micros = at.nanosecond() / 1_000 * 1_000;
    at.replace_nanosecond(micros)
        .expect("a whole number of microseconds is a valid nanosecond")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_clock_keeps_microseconds() {
        let at = Timestamp::UNIX_EPOCH
            .replace_nanosecond(747_168_854)
            .unwrap();
        assert_eq!(to_micros(at).nanosecond(), 747_168_000);
        assert_eq!(SystemClock.now().nanosecond() % 1_000, 0);
    }
}
