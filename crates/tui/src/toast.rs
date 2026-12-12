//! Toasts (decision K17): short-lived messages in a corner, kept in state so the pure view (and
//! the snapshot tests) see them. Success and info messages become toasts instead of taking the
//! notice line; warnings and errors keep the notice line until the next key.
//!
//! Time is the console's clock ([`crate::Msg::Tick`]): a toast lives [`LIFETIME`] from the tick
//! it was shown at, and at most [`VISIBLE`] show at once, newest last.

use std::time::Duration;

use crate::state::Level;

/// How long an info toast stays.
pub const LIFETIME: Duration = Duration::from_secs(4);
/// Toasts shown at once, the newest; an older toast behind them is not shown and expires on
/// its own clock, since a burst of messages matters less than the latest ones.
pub const VISIBLE: usize = 3;
/// Toasts kept at most; the oldest drop off beyond this.
const KEPT: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// Numbers toasts, so a view can key and animate each.
    pub id: u64,
    pub level: Level,
    pub text: String,
    /// The tick it disappears at.
    pub until: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Toasts {
    items: Vec<Toast>,
    next: u64,
}

impl Toasts {
    /// Shows `text` from `now`.
    pub fn push(&mut self, level: Level, text: impl Into<String>, now: Duration) {
        self.next += 1;
        self.items.push(Toast {
            id: self.next,
            level,
            text: text.into(),
            until: now + LIFETIME,
        });
        if self.items.len() > KEPT {
            self.items.remove(0);
        }
    }

    /// Drops the toasts whose time is up; whether any did.
    pub fn expire(&mut self, now: Duration) -> bool {
        let before = self.items.len();
        self.items.retain(|toast| toast.until > now);
        self.items.len() != before
    }

    /// The toasts on screen: at most [`VISIBLE`], oldest first.
    pub fn visible(&self) -> &[Toast] {
        let start = self.items.len().saturating_sub(VISIBLE);
        &self.items[start..]
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The id of the newest toast, so the runtime can slide new ones in.
    pub fn newest(&self) -> Option<u64> {
        self.items.last().map(|toast| toast.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toast_expires_after_four_seconds() {
        let mut toasts = Toasts::default();
        toasts.push(Level::Info, "Saved.", Duration::from_secs(10));
        assert!(!toasts.expire(Duration::from_millis(13_999)));
        assert_eq!(toasts.visible().len(), 1);
        assert!(toasts.expire(Duration::from_secs(14)));
        assert!(toasts.is_empty());
    }

    #[test]
    fn at_most_three_show_newest_last() {
        let mut toasts = Toasts::default();
        for n in 1..=5 {
            toasts.push(Level::Info, format!("t{n}"), Duration::ZERO);
        }
        let shown: Vec<_> = toasts.visible().iter().map(|t| t.text.as_str()).collect();
        assert_eq!(shown, ["t3", "t4", "t5"]);
        assert_eq!(toasts.newest(), Some(5));
    }
}
