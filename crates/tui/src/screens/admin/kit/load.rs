//! One screen's loading: the latest request (replies to older ones are stale), whether it is
//! in flight (at most one at a time, K7), and the last failure, shown above the data it leaves
//! in place (K18: stale data is kept and marked).

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Load {
    /// The latest request; a reply to another is dropped.
    pub request: u64,
    pub loading: bool,
    /// The last load answered at least once in this session.
    pub loaded: bool,
    /// The last failure, until a load succeeds.
    pub error: Option<String>,
}

impl Load {
    /// Starts a request, unless one is in flight. Returns its number.
    pub fn begin(&mut self) -> Option<u64> {
        if self.loading {
            return None;
        }
        self.loading = true;
        self.request += 1;
        Some(self.request)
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
}
