//! One screen's loading: the latest request (replies to older ones are stale), whether it is
//! in flight (at most one at a time, K7), and the last failure, shown above the data it leaves
//! in place (K18: stale data is kept and marked).
//!
//! A query that changes while a request is in flight (a new filter, another selection) does not
//! start a second request: [`Load::restart`] marks the one in flight superseded, and its reply
//! is dropped for the newest query ([`Load::superseded`]).

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Load {
    /// The latest request; a reply to another is dropped.
    pub request: u64,
    pub loading: bool,
    /// The last load answered at least once in this session.
    pub loaded: bool,
    /// The last failure, until a load succeeds.
    pub error: Option<String>,
    /// The query changed while the request in flight was out: its reply is dropped and the
    /// newest query is sent instead.
    pub requery: bool,
}

impl Load {
    /// Starts a request, unless one is in flight. Returns its number.
    pub fn begin(&mut self) -> Option<u64> {
        if self.loading {
            return None;
        }
        self.loading = true;
        self.requery = false;
        self.request += 1;
        Some(self.request)
    }

    /// Starts a request for a changed query: now when nothing is in flight, otherwise once the
    /// request in flight answers (see [`Load::superseded`]).
    pub fn restart(&mut self) -> Option<u64> {
        if self.loading {
            self.requery = true;
            return None;
        }
        self.begin()
    }

    /// After [`Load::accept`]: whether that reply answers an older query, to be dropped for a
    /// new request.
    pub fn superseded(&mut self) -> bool {
        std::mem::take(&mut self.requery)
    }

    /// Whether a reply to `request` is current; it ends the request.
    pub fn accept(&mut self, request: u64) -> bool {
        if request != self.request || !self.loading {
            return false;
        }
        self.loading = false;
        true
    }

    pub fn succeeded(&mut self) {
        self.loaded = true;
        self.error = None;
    }

    pub fn failed(&mut self, error: &crate::remote::RemoteError) {
        self.error = Some(error.to_string());
    }

    /// The request stopped without a reply (the root reported it).
    pub fn interrupted(&mut self) {
        self.loading = false;
        self.requery = false;
    }

    /// Forgets the session; the counter moves on so no reply lands in the next one.
    pub fn forget(&mut self) {
        *self = Self {
            request: self.request + 1,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_request_at_a_time_and_stale_replies_are_dropped() {
        let mut load = Load::default();
        let first = load.begin().unwrap();
        assert_eq!(load.begin(), None);
        assert!(load.accept(first));
        assert!(!load.accept(first), "answered once");
        let second = load.begin().unwrap();
        load.forget();
        assert!(!load.accept(second));
        assert!(load.begin().unwrap() > second);
    }

    #[test]
    fn a_changed_query_waits_for_the_request_in_flight() {
        let mut load = Load::default();
        let first = load.restart().unwrap();
        assert_eq!(load.restart(), None, "never two requests at once");
        assert_eq!(load.restart(), None);
        assert!(load.accept(first));
        assert!(load.superseded(), "the reply answers the old query");
        let second = load.begin().unwrap();
        assert!(load.accept(second));
        assert!(!load.superseded());
    }
}
